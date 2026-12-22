import Foundation

public enum SendMode: String, Sendable { case auto, queue, steer, restart }
public enum TurnState: String, Sendable { case busy, idle, waiting, unknown }
public enum DeliveryState: String, Sendable {
    case queued, dispatching, accepted, consumed, responded, cancelled, failed, uncertain
}

/// One message handed to the session: the delivery that carries it, the message and its conversation.
public struct Inbound: Sendable {
    public let delivery: Doc
    public let message: Doc
    public let conversation: Doc

    public var deliveryId: String { delivery["id"].string ?? "" }
    public var messageId: String { message["id"].string ?? "" }
    public var conversationId: String { message["conversation_id"].string ?? "" }
    public var text: String { message["text"].string ?? "" }
    /// The envelope's `from`: kind `user` is the owner, `service` a named service, `binding` another session.
    public var sender: Doc { message["from"] }
    /// A task notice's `kind`, `task_id` and, for a question, `question_id`; null for other messages.
    public var notice: Doc { message["notice"] }
}

/// A posted message. `created` is false when the same `client_message_id` was posted before.
public struct SendResult: Sendable {
    public let created: Bool
    public let message: Doc
    public let deliveries: [Doc]
    public let raw: Doc
    public var messageId: String { message["id"].string ?? "" }
    /// Set when only the owner reads the post.
    public var reaches: String? { raw["reaches"].string }

    init(_ answer: Answer, _ what: String) throws {
        let doc = try answer.doc(what)
        created = answer.status == 201
        message = doc["message"]
        deliveries = doc["deliveries"].array ?? []
        raw = doc
    }
}

func sendBody(_ text: String, recipients: [String]?, parentId: String?, mode: SendMode, clientMessageId: String?) -> [String: JSONValue] {
    var body: [String: JSONValue] = [
        "client_message_id": .string(clientMessageId ?? newMessageId()), "text": .string(text), "mode": .string(mode.rawValue),
    ]
    if let recipients { body["recipients"] = .array(recipients.map { .string($0) }) }
    if let parentId { body["parent_id"] = .string(parentId) }
    return body
}

/// What the broker answered a registration with, apart from the token.
public struct Registration: Sendable {
    public let binding: Doc
    public let ownerId: String
    public let ownerName: String
    public let brokerVersion: String
    public var bindingId: String { binding["id"].string ?? "" }
}

/// A session's connection to the broker, with the per-binding token it got at registration.
///
///     let agent = try await AgentClient.register(
///         baseURL: url, enrollmentToken: enrollment, provider: "claude", nativeId: "job-7", title: "job seven")
///     keep(agent.token)  // to come back with AgentClient(baseURL:token:)
public actor AgentClient: CustomStringConvertible {
    private let http: Transport
    /// The per-binding token. Keep it to come back as this session; never log it.
    public nonisolated let token: String
    public nonisolated let registration: Registration?
    private var turnSeq = 0

    public nonisolated var description: String { "AgentClient(baseURL: \(http.baseURL))" }
    public nonisolated var baseURL: String { http.baseURL }

    public init(baseURL: String, token: String, options: ClientOptions = ClientOptions()) throws {
        try self.init(baseURL: baseURL, token: token, registration: nil, options: options)
    }

    private init(baseURL: String, token: String, registration: Registration?, options: ClientOptions) throws {
        self.http = try Transport(baseURL: baseURL, options: options)
        self.token = token
        self.registration = registration
    }

    /// Present the enrollment token once and keep the binding's token. Registering again with the same `nativeId`
    /// needs `currentToken`, or the owner's release.
    public static func register(
        baseURL: String, enrollmentToken: String, provider: String, nativeId: String, title: String,
        workspace: String = "", endpointRef: String = "",
        capabilities: Doc = ["tasks": true, "send_modes": ["auto", "queue"]],
        currentToken: String = "", adapter: Doc? = nil, options: ClientOptions = ClientOptions()
    ) async throws -> AgentClient {
        let transport = try Transport(baseURL: baseURL, options: ClientOptions(timeout: options.timeout, retries: 0))
        var body: [String: JSONValue] = [
            "provider": .string(provider), "native_id": .string(nativeId), "title": .string(title),
            "workspace": .string(workspace), "endpoint_ref": .string(endpointRef), "capabilities": capabilities,
            "current_token": .string(currentToken),
        ]
        if let adapter { body["adapter"] = adapter }
        let doc = try await transport.request("POST", "/api/adapter/register", body: .object(body), token: enrollmentToken)
            .doc("register")
        guard let token = doc["token"].string else {
            throw DuplexError(kind: .usage, detail: "register: the broker gave no token")
        }
        let registration = Registration(
            binding: doc["binding"], ownerId: doc["owner_id"].string ?? "", ownerName: doc["owner_name"].string ?? "",
            brokerVersion: doc["broker_version"].string ?? "")
        return try AgentClient(baseURL: baseURL, token: token, registration: registration, options: options)
    }

    private func call(
        _ method: String, _ path: String, body: [String: JSONValue]? = nil, query: [(String, String)] = [],
        idempotent: Bool? = nil
    ) async throws -> Answer {
        try await http.request(method, path, body: body.map { .object($0) }, query: query, token: token, idempotent: idempotent)
    }

    // The session

    public func binding() async throws -> Doc { try await call("GET", "/api/adapter/binding").doc("binding") }

    public func heartbeat() async throws { _ = try await call("POST", "/api/adapter/heartbeat", idempotent: true) }

    public func retitle(_ title: String) async throws -> Doc {
        try await call("POST", "/api/adapter/title", body: ["title": .string(title)], idempotent: true).doc("retitle")
    }

    /// Report the turn state; the client raises the reading's `seq` itself.
    public func setTurn(_ state: TurnState, waitingFor: String? = nil) async throws -> Doc {
        turnSeq += 1
        let body: [String: JSONValue] = [
            "state": .string(state.rawValue), "waiting_for": waitingFor.map { .string($0) } ?? .null, "seq": .int(turnSeq),
        ]
        return try await call("POST", "/api/adapter/turn", body: body, idempotent: true).doc("turn")
    }

    // Receiving

    /// Take the next delivery, left `dispatching`. Nil when nothing waits.
    public func claim() async throws -> Inbound? {
        let answer = try await call("POST", "/api/adapter/claim")
        if answer.status == 204 || answer.data.isNull { return nil }
        let doc = try answer.doc("claim")
        if doc["delivery"].isNull { return nil }  // a re-wake of a delivery already in flight
        return Inbound(delivery: doc["delivery"], message: doc["message"], conversation: doc["conversation"])
    }

    /// The next message, waiting up to `timeout` seconds for one. With `markRead` (the default) the delivery goes
    /// to `accepted` and `consumed` at once: the read receipt the sender gets.
    public func receive(timeout: TimeInterval = 0, pollInterval: TimeInterval = 1, markRead: Bool = true) async throws -> Inbound? {
        let deadline = Date().addingTimeInterval(timeout)
        while true {
            if let inbound = try await claim() {
                if markRead { _ = try await self.markRead(inbound.deliveryId) }
                return inbound
            }
            let remaining = deadline.timeIntervalSinceNow
            if remaining <= 0 { return nil }
            try await Task.sleep(for: .seconds(min(pollInterval, remaining)))
        }
    }

    public func deliveryState(_ deliveryId: String, _ state: DeliveryState, reason: String? = nil) async throws -> Doc {
        var body: [String: JSONValue] = ["state": .string(state.rawValue)]
        if let reason { body["reason"] = .string(reason) }
        return try await call("POST", "/api/adapter/deliveries/\(try segment(deliveryId))/state", body: body, idempotent: true)
            .doc("delivery state")
    }

    /// Accept and consume a delivery: the sender's read receipt.
    public func markRead(_ deliveryId: String) async throws -> Doc {
        _ = try await deliveryState(deliveryId, .accepted)
        return try await deliveryState(deliveryId, .consumed)
    }

    public func markResponded(_ deliveryId: String) async throws -> Doc { try await deliveryState(deliveryId, .responded) }

    /// This session's own deliveries in the given states, to pick up after a restart.
    public func deliveries(in states: [DeliveryState]) async throws -> [Doc] {
        try await call("GET", "/api/adapter/deliveries", query: [("state", states.map(\.rawValue).joined(separator: ","))])
            .list("deliveries")
    }

    /// Read receipts for this session's messages since the last call, each reported once.
    public func receipts() async throws -> [Doc] { try await call("POST", "/api/adapter/receipts").list("receipts") }

    // Sending and reading history

    /// Post into a conversation. `clientMessageId` is the idempotency key: repeat a call with the same one and the
    /// broker answers with the first post instead of posting again.
    public func send(
        _ conversationId: String, _ text: String, recipients: [String]? = nil, parentId: String? = nil,
        mode: SendMode = .auto, clientMessageId: String? = nil
    ) async throws -> SendResult {
        var body = sendBody(text, recipients: recipients, parentId: parentId, mode: mode, clientMessageId: clientMessageId)
        body["conversation_id"] = .string(conversationId)
        return try SendResult(try await call("POST", "/api/adapter/messages", body: body, idempotent: true), "send")
    }

    public func conversations() async throws -> [Doc] { try await call("GET", "/api/adapter/conversations").list("conversations") }

    public func conversation(_ conversationId: String) async throws -> Doc {
        try await call("GET", "/api/adapter/conversations/\(try segment(conversationId))").doc("conversation")
    }

    public func members(_ conversationId: String) async throws -> [Doc] {
        try await conversation(conversationId)["members"].array ?? []
    }

    /// A message with its deliveries (state and who has read it) and events.
    public func message(_ messageId: String) async throws -> Doc {
        try await call("GET", "/api/adapter/messages/\(try segment(messageId))").doc("message")
    }

    /// Events in a conversation after sequence `after`, oldest first (at most 500 a call).
    public func history(_ conversationId: String, after: Int = 0, limit: Int = 100) async throws -> [Doc] {
        try await call(
            "GET", "/api/adapter/conversations/\(try segment(conversationId))/events",
            query: [("after", String(after)), ("limit", String(limit))]
        ).list("history")
    }

    // Notices

    /// Each sender that posts notices to this session, with its counts; nothing is marked read.
    public func notices() async throws -> [Doc] {
        try await call("GET", "/api/adapter/notices").doc("notices")["senders"].array ?? []
    }

    /// One sender's notices, oldest first; what is returned is marked read.
    public func notices(from sender: String, after: Int? = nil, limit: Int = 50) async throws -> Doc {
        var query = [("limit", String(limit))]
        if let after { query.append(("after", String(after))) }
        return try await call("GET", "/api/adapter/notices/\(try segment(sender))", query: query).doc("notices")
    }

    // Tasks: the names of the `bridge_task_*` tools

    /// Delegate by ID or exact title. Both sessions need the tasks capability.
    /// Reuse a key with identical inputs from the same binding to recover a lost reply.
    /// Without a key the client sends once.
    public func taskDelegate(
        to: String, task: String, doneWhen: String, parentTaskId: String? = nil, mode: SendMode = .auto,
        idempotencyKey: String? = nil
    ) async throws -> Doc {
        var body: [String: JSONValue] = [
            "to": .string(to), "task": .string(task), "done_when": .string(doneWhen), "mode": .string(mode.rawValue),
        ]
        if let parentTaskId { body["parent_task_id"] = .string(parentTaskId) }
        if let idempotencyKey { body["idempotency_key"] = .string(idempotencyKey) }
        let path = idempotencyKey == nil ? "/api/adapter/tasks" : "/api/adapter/tasks/keyed"
        return try await call("POST", path, body: body, idempotent: idempotencyKey != nil).doc("taskDelegate")
    }

    public enum TaskRole: String, Sendable { case requester, assignee, both }

    public func tasks(role: TaskRole = .both, open: Bool = true) async throws -> [Doc] {
        try await call("GET", "/api/adapter/tasks", query: [("role", role.rawValue), ("open", flag(open))]).list("tasks")
    }

    /// The task with its children, open questions and, once ended, its result.
    public func taskStatus(_ taskId: String) async throws -> Doc {
        try await call("GET", "/api/adapter/tasks/\(try segment(taskId))").doc("taskStatus")
    }

    public enum Outcome: String, Sendable { case done, failed }

    public func taskReport(_ taskId: String, outcome: Outcome, result: String) async throws -> Doc {
        try await call(
            "POST", "/api/adapter/tasks/\(try segment(taskId))/report",
            body: ["outcome": .string(outcome.rawValue), "result": .string(result)]
        ).doc("taskReport")
    }

    public func taskAsk(_ taskId: String, question: String) async throws -> Doc {
        try await call("POST", "/api/adapter/tasks/\(try segment(taskId))/questions", body: ["question": .string(question)])
            .doc("taskAsk")
    }

    public func taskAnswer(_ questionId: String, answer: String) async throws -> Doc {
        try await call("POST", "/api/adapter/questions/\(try segment(questionId))/answer", body: ["answer": .string(answer)])
            .doc("taskAnswer")
    }

    public func taskWithdraw(_ questionId: String) async throws -> Doc {
        try await call("POST", "/api/adapter/questions/\(try segment(questionId))/withdraw").doc("taskWithdraw")
    }

    public func taskCancel(_ taskId: String, reason: String? = nil) async throws -> Doc {
        try await call(
            "POST", "/api/adapter/tasks/\(try segment(taskId))/cancel", body: reason.map { ["reason": .string($0)] }
        ).doc("taskCancel")
    }
}
