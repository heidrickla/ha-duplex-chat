import Foundation

/// A service request as the broker keeps it. `state` is `queued`, `delivered`, `answered`, `cancelled`, `failed` or
/// `expired`; `answer` is `{message_id, text, sent_at}` once the session replied.
public struct RequestRecord: Sendable {
    public let clientMessageId: String
    public let state: String
    public let answer: Doc
    /// True when this call stored the request; false for a repeat of one already stored.
    public let created: Bool
    public let raw: Doc

    public var answered: Bool { state == "answered" }
    public var done: Bool { ["answered", "cancelled", "failed", "expired"].contains(state) }
    public var answerText: String? { answer["text"].string }

    init(_ doc: Doc, created: Bool) {
        clientMessageId = doc["client_message_id"].string ?? ""
        state = doc["state"].string ?? ""
        answer = doc["answer"]
        self.created = created
        raw = doc
    }
}

/// A service is named by the broker's `services` option, and its token only works under its own name.
public struct ServiceClient: Sendable, CustomStringConvertible {
    public let name: String
    private let http: Transport
    private let token: String
    private let root: String

    public var description: String { "ServiceClient(baseURL: \(http.baseURL), name: \(name))" }

    public init(baseURL: String, name: String, token: String, options: ClientOptions = ClientOptions()) throws {
        self.name = name
        self.root = "/api/service/\(try segment(name))"
        self.token = token
        self.http = try Transport(baseURL: baseURL, options: options)
    }

    /// Post status data (up to 500 characters) to a session's notices; it wakes nobody. A repeat of the same
    /// `clientMessageId` posts nothing and answers with the same ids. Returns the broker's answer and whether it was
    /// newly stored.
    public func notice(bindingId: String, text: String, clientMessageId: String? = nil) async throws -> (doc: Doc, created: Bool) {
        let body: JSONValue = [
            "binding_id": .string(bindingId), "client_message_id": .string(clientMessageId ?? newMessageId()),
            "text": .string(text),
        ]
        let answer = try await http.request("POST", "\(root)/notices", body: body, token: token, idempotent: true)
        return (try answer.doc("notice"), answer.status == 201)
    }

    /// Ask a session to act: `to` is its id or its title as typed, `text` up to 500 characters. The same
    /// `clientMessageId` and text answers with the first request instead of waking the session again. A name no live
    /// session has, or two share, is a `.invalid` error with code `no_recipient`.
    public func request(to: String, text: String, clientMessageId: String? = nil) async throws -> RequestRecord {
        try await postRequest(["to": .string(to)], text: text, clientMessageId: clientMessageId)
    }

    /// Send only to this exact binding. A missing ID never resolves to a session by title.
    public func request(bindingId: String, text: String, clientMessageId: String? = nil) async throws -> RequestRecord {
        try await postRequest(["binding_id": .string(bindingId)], text: text, clientMessageId: clientMessageId)
    }

    private func postRequest(_ address: [String: JSONValue], text: String, clientMessageId: String?) async throws -> RequestRecord {
        var fields = address
        fields["client_message_id"] = .string(clientMessageId ?? newMessageId())
        fields["text"] = .string(text)
        let body = JSONValue.object(fields)
        let answer = try await http.request("POST", "\(root)/requests", body: body, token: token, idempotent: true)
        return RequestRecord(try answer.doc("request"), created: answer.status == 201)
    }

    public func requestStatus(_ clientMessageId: String) async throws -> RequestRecord {
        let answer = try await http.request("GET", "\(root)/requests/\(try segment(clientMessageId))", token: token)
        return RequestRecord(try answer.doc("request status"), created: false)
    }

    /// Read the request until it ends or `timeout` seconds pass; the last record is returned either way.
    public func waitForAnswer(_ clientMessageId: String, timeout: TimeInterval = 60, pollInterval: TimeInterval = 1) async throws
        -> RequestRecord
    {
        let deadline = Date().addingTimeInterval(timeout)
        while true {
            let current = try await requestStatus(clientMessageId)
            let remaining = deadline.timeIntervalSinceNow
            if current.done || remaining <= 0 { return current }
            try await Task.sleep(for: .seconds(min(pollInterval, remaining)))
        }
    }

    /// The live sessions: `id`, `title`, `provider`, `active`.
    public func sessions() async throws -> [Doc] {
        try await http.request("GET", "\(root)/sessions", token: token).list("sessions")
    }

    /// The orchestrator role: `state` (`active`, `inactive`, `unassigned`) and `binding_id`.
    public func orchestrator() async throws -> Doc {
        try await http.request("GET", "\(root)/roles/ha-management-orchestrator", token: token).doc("orchestrator")
    }
}
