import Foundation

/// A failed call. `status` is nil when the broker was not reached; `code` and `detail` are the broker's own
/// `{"error", "detail"}`. The text never holds a token the client was given.
public struct DuplexError: Error, Sendable, CustomStringConvertible, LocalizedError {
    public enum Kind: Sendable, Equatable {
        /// 400
        case badRequest
        /// 401: no token, or one the route does not take.
        case unauthenticated
        /// 403: a wrong or superseded token, a wrong pairing code, or an action the caller may not take.
        case forbidden
        /// 404
        case notFound
        /// 409: a repeated `client_message_id` with other content, a stopped conversation, an ended task.
        case conflict
        /// 410
        case gone
        /// 422: read and refused (`invalid`, `mode_unsupported`, `tasks_unsupported`, `no_recipient`).
        case invalid
        /// 429: see `retryAfter`.
        case rateLimited
        /// 5xx
        case server
        /// The broker was not reached or its answer was not read.
        case transport
        /// Any other status.
        case other
        /// A value this SDK refused to send, or an answer of an unexpected shape.
        case usage
    }

    public let kind: Kind
    public let status: Int?
    public let code: String
    public let detail: String
    public let method: String
    public let path: String
    public let retryAfter: Double?

    public init(
        kind: Kind, detail: String, status: Int? = nil, code: String? = nil, method: String = "", path: String = "",
        retryAfter: Double? = nil
    ) {
        self.kind = kind
        self.detail = detail
        self.status = status
        self.code = code ?? "error"
        self.method = method
        self.path = path
        self.retryAfter = retryAfter
    }

    public var description: String {
        let label = status.map { "\($0) \(code)" } ?? code
        let where_ = method.isEmpty ? "" : " (\(method) \(path))"
        return "\(label): \(detail)\(where_)"
    }

    public var errorDescription: String? { description }

    static func kind(forStatus status: Int) -> Kind {
        switch status {
        case 400: .badRequest
        case 401: .unauthenticated
        case 403: .forbidden
        case 404: .notFound
        case 409: .conflict
        case 410: .gone
        case 422: .invalid
        case 429: .rateLimited
        case 500...599: .server
        default: .other
        }
    }

    private static let codes: [Int: String] = [
        400: "bad_request", 401: "unauthenticated", 403: "forbidden", 404: "not_found", 409: "conflict",
        410: "gone", 422: "invalid", 429: "too_many_requests",
    ]

    /// The error for a failed answer, with every token in `secrets` cut out of its text.
    static func make(
        status: Int, body: JSONValue, method: String, path: String, secrets: [String], retryAfter: String?
    ) -> DuplexError {
        var code = codes[status] ?? "error"
        var detail = "HTTP \(status)"
        if let named = body["error"].string, !named.isEmpty { code = named }
        switch body["detail"] {
        case .string(let text): detail = text
        case .array(let items):
            // FastAPI's validation list: [{loc, msg}].
            let parts = items.map { item -> String in
                guard item.object != nil else { return item.string ?? "" }
                let place = (item["loc"].array ?? []).compactMap(\.string).filter { $0 != "body" }.joined(separator: ".")
                return place.isEmpty ? (item["msg"].string ?? "") : "\(place): \(item["msg"].string ?? "")"
            }
            detail = parts.joined(separator: "; ")
        default:
            if let raw = body.string, !raw.isEmpty { detail = String(raw.prefix(300)) }
        }
        for secret in secrets where !secret.isEmpty {
            detail = detail.replacingOccurrences(of: secret, with: "[redacted]")
        }
        return DuplexError(
            kind: kind(forStatus: status), detail: detail, status: status, code: code, method: method, path: path,
            retryAfter: retryAfter.flatMap(Double.init))
    }
}
