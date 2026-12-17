import Foundation

public enum ControlAction: String, Sendable { case pause, resume, stop }
public enum ConversationMode: String, Sendable {
    case userDirected = "user_directed"
    case consult
}

private let orchestratorPath = "/api/roles/ha-management-orchestrator"

/// Calls the owner API as the owner. A device token is the credential: `OwnerClient.enroll` trades the pairing code
/// for one, once.
public actor OwnerClient: CustomStringConvertible {
    private let http: Transport
    private var deviceToken: String

    public nonisolated var description: String { "OwnerClient(baseURL: \(http.baseURL))" }
    public nonisolated var baseURL: String { http.baseURL }

    /// The device token. Keep it to come back as this device; never log it.
    public var token: String { deviceToken }

    public init(baseURL: String, token: String, options: ClientOptions = ClientOptions()) throws {
        self.http = try Transport(baseURL: baseURL, options: options)
        self.deviceToken = token
    }

    /// Pair with the add-on's pairing code and keep the device token. Five wrong codes lock the address out for a
    /// minute.
    public static func enroll(
        baseURL: String, pairingCode: String, deviceName: String = "sdk", options: ClientOptions = ClientOptions()
    ) async throws -> OwnerClient {
        let transport = try Transport(baseURL: baseURL, options: ClientOptions(timeout: options.timeout, retries: 0))
        let body: JSONValue = ["pairing_code": .string(pairingCode), "device_name": .string(deviceName)]
        let doc = try await transport.request("POST", "/api/device/enroll", body: body, token: nil).doc("enroll")
        guard let token = doc["token"].string else {
            throw DuplexError(kind: .usage, detail: "enroll: the broker gave no token")
        }
        return try OwnerClient(baseURL: baseURL, token: token, options: options)
    }

    private func call(
        _ method: String, _ path: String, body: [String: JSONValue]? = nil, query: [(String, String)] = [],
        idempotent: Bool? = nil
    ) async throws -> Answer {
        try await http.request(method, path, body: body.map { .object($0) }, query: query, token: deviceToken, idempotent: idempotent)
    }

    /// Get a new device token and use it from now on; the old one works for the broker's grace period.
    public func rotateToken() async throws -> String {
        let doc = try await call("POST", "/api/device/token/rotate").doc("rotate")
        guard let fresh = doc["token"].string else { throw DuplexError(kind: .usage, detail: "rotate: the broker gave no token") }
        deviceToken = fresh
        return fresh
    }

    // Overview

    public func status(days: Int = 90) async throws -> Doc {
        try await call("GET", "/api/status", query: [("days", String(days))]).doc("status")
    }

    public func sessions(idle: Bool = false, expired: Bool = false, olderThanDays: Int? = nil) async throws -> [Doc] {
        var query: [(String, String)] = []
        if idle { query.append(("idle", "1")) }
        if expired { query.append(("expired", "1")) }
        if let olderThanDays { query.append(("older_than_days", String(olderThanDays))) }
        return try await call("GET", "/api/sessions", query: query).list("sessions")
    }

    public func releaseSession(_ bindingId: String) async throws -> Doc {
        try await call("POST", "/api/sessions/\(try segment(bindingId))/release").doc("release")
    }

    public func retireSession(_ bindingId: String) async throws -> Doc {
        try await call("POST", "/api/sessions/\(try segment(bindingId))/retire").doc("retire")
    }

    public func retireIdle(days: Int, bindingIds: [String]) async throws -> [String] {
        let body: [String: JSONValue] = ["days": .int(days), "binding_ids": .array(bindingIds.map { .string($0) })]
        let doc = try await call("POST", "/api/sessions/retire-idle", body: body).doc("retire idle")
        return (doc["retired"].array ?? []).compactMap(\.string)
    }

    public func orchestrator() async throws -> Doc { try await call("GET", orchestratorPath).doc("orchestrator") }

    /// Assign a live Claude or Codex session, or clear the role with nil.
    public func assignOrchestrator(_ bindingId: String?) async throws -> Doc {
        try await call("POST", orchestratorPath, body: ["binding_id": bindingId.map { .string($0) } ?? .null], idempotent: true)
            .doc("orchestrator")
    }

    // Conversations

    public func conversations() async throws -> [Doc] { try await call("GET", "/api/conversations").list("conversations") }

    public func createGroup(_ title: String, mode: ConversationMode = .userDirected) async throws -> Doc {
        try await call("POST", "/api/conversations", body: ["title": .string(title), "mode": .string(mode.rawValue)])
            .doc("create group")
    }

    /// The owner's direct conversation with a session, opened if need be.
    public func openDirect(_ bindingId: String) async throws -> Doc {
        try await call("POST", "/api/direct-conversations", body: ["binding_id": .string(bindingId)], idempotent: true)
            .doc("open direct")
    }

    /// The conversation with `members`, `collaboration` and `last_event_seq`.
    public func conversation(_ conversationId: String) async throws -> Doc {
        try await call("GET", "/api/conversations/\(try segment(conversationId))").doc("conversation")
    }

    public func addMember(_ conversationId: String, bindingId: String) async throws {
        _ = try await call(
            "POST", "/api/conversations/\(try segment(conversationId))/members", body: ["binding_id": .string(bindingId)],
            idempotent: true)
    }

    public func setMode(_ conversationId: String, _ mode: ConversationMode) async throws -> Doc {
        try await call(
            "POST", "/api/conversations/\(try segment(conversationId))/mode", body: ["mode": .string(mode.rawValue)], idempotent: true
        ).doc("mode")
    }

    public func startCollaboration(_ conversationId: String, objective: String, maxTurns: Int = 6, minutes: Double = 10)
        async throws -> Doc
    {
        let body: [String: JSONValue] = [
            "objective": .string(objective), "max_turns": .int(maxTurns), "minutes": .double(minutes),
        ]
        return try await call("POST", "/api/conversations/\(try segment(conversationId))/collaboration", body: body)
            .doc("collaboration")
    }

    public func stopCollaboration(_ conversationId: String) async throws -> Doc {
        try await call("DELETE", "/api/conversations/\(try segment(conversationId))/collaboration").doc("collaboration")
    }

    /// Pause or resume peer delivery, or stop: cancel every message still queued.
    public func control(_ conversationId: String, _ action: ControlAction) async throws -> Doc {
        try await call(
            "POST", "/api/conversations/\(try segment(conversationId))/control", body: ["action": .string(action.rawValue)]
        ).doc("control")
    }

    public func archive(_ conversationId: String) async throws -> Doc {
        try await call("POST", "/api/conversations/\(try segment(conversationId))/archive").doc("archive")
    }

    public func restore(_ conversationId: String) async throws -> Doc {
        try await call("POST", "/api/conversations/\(try segment(conversationId))/restore").doc("restore")
    }

    // Messages

    /// Post as the owner. A group needs `recipients` (member session ids); a direct conversation takes none.
    /// `clientMessageId` is the idempotency key: the same id and text answers with the first post (`created` false),
    /// the same id with other text is a `.conflict` error.
    public func send(
        _ conversationId: String, _ text: String, recipients: [String]? = nil, parentId: String? = nil,
        mode: SendMode = .auto, clientMessageId: String? = nil
    ) async throws -> SendResult {
        let body = sendBody(text, recipients: recipients, parentId: parentId, mode: mode, clientMessageId: clientMessageId)
        return try SendResult(
            try await call("POST", "/api/conversations/\(try segment(conversationId))/messages", body: body, idempotent: true), "send")
    }

    /// One message with each recipient's delivery: `state`, `read`, `read_at` and `reason`.
    public func message(_ messageId: String) async throws -> Doc {
        try await call("GET", "/api/messages/\(try segment(messageId))").doc("message")
    }

    /// Search message history; the answer has `results` and `next_before` (pass it as `before`; null ends).
    public func search(
        _ q: String? = nil, conversationId: String? = nil, since: Double? = nil, until: Double? = nil, limit: Int? = nil,
        before: String? = nil
    ) async throws -> Doc {
        var body: [String: JSONValue] = [:]
        if let q { body["q"] = .string(q) }
        if let conversationId { body["conversation_id"] = .string(conversationId) }
        if let since { body["since"] = .double(since) }
        if let until { body["until"] = .double(until) }
        if let limit { body["limit"] = .int(limit) }
        if let before { body["before"] = .string(before) }
        return try await call("POST", "/api/messages/search", body: body, idempotent: true).doc("search")
    }

    /// Events after the cursor `after` (a page is at most 1000).
    public func events(_ conversationId: String, after: Int = 0, limit: Int = 500) async throws -> [Doc] {
        try await call(
            "GET", "/api/conversations/\(try segment(conversationId))/events",
            query: [("after", String(after)), ("limit", String(limit))]
        ).list("events")
    }

    /// Every event after the cursor, paging until the log ends.
    public func allEvents(_ conversationId: String, after: Int = 0, page: Int = 500) async throws -> [Doc] {
        var cursor = after
        var found: [Doc] = []
        while true {
            let events = try await self.events(conversationId, after: cursor, limit: page)
            found += events
            guard events.count >= page, let last = events.last?["seq"].int else { return found }
            cursor = last
        }
    }

    /// Send the owner's message again to another session.
    public func redirect(_ deliveryId: String, to: String, expectedState: String) async throws -> Doc {
        try await call(
            "POST", "/api/deliveries/\(try segment(deliveryId))/redirect",
            body: ["to": .string(to), "expected_state": .string(expectedState)]
        ).doc("redirect")
    }

    // Tasks

    public func tasks(open: Bool = true) async throws -> [Doc] {
        try await call("GET", "/api/tasks", query: [("open", flag(open))]).list("tasks")
    }

    /// A task with its `events`.
    public func task(_ taskId: String) async throws -> Doc { try await call("GET", "/api/tasks/\(try segment(taskId))").doc("task") }

    public func cancelTask(_ taskId: String, reason: String? = nil) async throws -> Doc {
        try await call("POST", "/api/tasks/\(try segment(taskId))/cancel", body: reason.map { ["reason": .string($0)] }).doc("cancel")
    }

    // What the broker did

    public func refusals() async throws -> [Doc] { try await call("GET", "/api/refusals").list("refusals") }
    public func limits() async throws -> [Doc] { try await call("GET", "/api/limits").list("limits") }
    public func wakerStarts() async throws -> [Doc] { try await call("GET", "/api/waker/starts").list("waker starts") }

    public func breaches(includeClosed: Bool = false) async throws -> [Doc] {
        try await call("GET", "/api/runtime/breaches", query: [("all", flag(includeClosed))]).list("breaches")
    }

    public func closeBreach(_ breachId: String) async throws -> Doc {
        try await call("POST", "/api/runtime/breaches/\(try segment(breachId))/close").doc("close")
    }

    public func devices() async throws -> [Doc] { try await call("GET", "/api/devices").list("devices") }

    public func setDeviceEnabled(_ deviceId: String, enabled: Bool) async throws -> Doc {
        try await call("POST", "/api/devices/\(try segment(deviceId))/\(enabled ? "enable" : "disable")", idempotent: true).doc("device")
    }

    // Live events

    /// The event WebSocket: `let live = try await owner.live()`, `try await live.subscribe(id, after: cursor)`, then
    /// `for try await message in live.messages`.
    public func live() async throws -> LiveEvents {
        try await LiveEvents.connect(baseURL: http.baseURL, token: deviceToken, timeout: http.options.timeout)
    }
}
