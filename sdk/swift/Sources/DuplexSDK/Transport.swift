import Foundation

#if canImport(FoundationNetworking)
    import FoundationNetworking
#endif

/// Options every client takes.
public struct ClientOptions: Sendable {
    /// Seconds before a call is given up.
    public var timeout: TimeInterval
    /// Repeats of a call that is safe to repeat: reads, and writes that carry an idempotency key.
    public var retries: Int
    /// Seconds before the first repeat, doubled each time.
    public var backoff: TimeInterval

    public init(timeout: TimeInterval = 30, retries: Int = 2, backoff: TimeInterval = 0.25) {
        self.timeout = timeout
        self.retries = max(0, retries)
        self.backoff = backoff
    }
}

/// A fresh idempotency key for a message, notice or request.
public func newMessageId() -> String {
    UUID().uuidString.replacingOccurrences(of: "-", with: "").lowercased()
}

struct Answer: Sendable {
    let status: Int
    let data: JSONValue
}

/// A redirect would carry the Authorization header to another address; the broker never redirects.
private final class NoRedirect: NSObject, URLSessionTaskDelegate, Sendable {
    func urlSession(
        _ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest, completionHandler: @escaping @Sendable (URLRequest?) -> Void
    ) {
        completionHandler(nil)
    }
}

private let pathSegmentAllowed = Set("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789._~:@=,+-")

/// One path segment: ids, session and service names, task and request keys. A value outside the closed set of
/// URL-safe characters, or `.` and `..`, is refused rather than encoded, so no id can reach another route.
func segment(_ value: String) throws -> String {
    guard !value.isEmpty, value.count <= 500, value != ".", value != "..", value.allSatisfy(pathSegmentAllowed.contains) else {
        throw DuplexError(kind: .usage, detail: "a path segment may hold letters, digits and the characters . _ ~ : @ = , + - only")
    }
    return value
}

/// Sends JSON to one broker. It holds no token: each call is handed the one to present.
struct Transport: Sendable {
    let baseURL: String
    let options: ClientOptions
    private let session: URLSession

    init(baseURL: String, options: ClientOptions) throws {
        guard let parsed = URLComponents(string: baseURL), let scheme = parsed.scheme?.lowercased(),
            scheme == "http" || scheme == "https", let host = parsed.host, !host.isEmpty
        else {
            throw DuplexError(
                kind: .usage, detail: "baseURL must be an http or https address such as http://homeassistant.local:8790")
        }
        if parsed.user != nil || parsed.password != nil {
            throw DuplexError(kind: .usage, detail: "baseURL must not carry credentials")
        }
        var origin = "\(scheme)://\(host)"
        if let port = parsed.port { origin += ":\(port)" }
        var path = parsed.percentEncodedPath
        while path.hasSuffix("/") { path.removeLast() }
        self.baseURL = origin + path
        self.options = options
        let configuration = URLSessionConfiguration.ephemeral
        configuration.timeoutIntervalForRequest = options.timeout
        configuration.timeoutIntervalForResource = options.timeout
        self.session = URLSession(configuration: configuration, delegate: NoRedirect(), delegateQueue: nil)
    }

    func request(
        _ method: String, _ path: String, body: JSONValue? = nil, query: [(String, String)] = [],
        token: String?, idempotent: Bool? = nil
    ) async throws -> Answer {
        let safe = idempotent ?? (method == "GET")
        var urlString = baseURL + path
        if !query.isEmpty {
            var components = URLComponents()
            components.queryItems = query.map { URLQueryItem(name: $0.0, value: $0.1) }
            urlString += "?" + (components.percentEncodedQuery ?? "")
        }
        guard let url = URL(string: urlString) else {
            throw DuplexError(kind: .usage, detail: "not a valid path", method: method, path: path)
        }
        var request = URLRequest(url: url, timeoutInterval: options.timeout)
        request.httpMethod = method
        request.setValue("application/json", forHTTPHeaderField: "accept")
        request.setValue("duplex-sdk-swift/0.1", forHTTPHeaderField: "user-agent")
        if let body {
            request.httpBody = try JSONEncoder().encode(body)
            request.setValue("application/json", forHTTPHeaderField: "content-type")
        }
        if let token, !token.isEmpty { request.setValue("Bearer \(token)", forHTTPHeaderField: "authorization") }
        let secrets = [token].compactMap { $0 }
        let attempts = 1 + (safe ? options.retries : 0)
        for attempt in 0..<attempts {
            let last = attempt == attempts - 1
            do {
                return try await once(request, method: method, path: path, secrets: secrets)
            } catch let error as DuplexError {
                if last { throw error }
                if error.kind == .rateLimited {
                    guard let wait = error.retryAfter, wait <= 5 else { throw error }
                    try await Task.sleep(for: .seconds(wait))
                    continue
                }
                let retryable = error.kind == .transport || (error.kind == .server && [502, 503, 504].contains(error.status ?? 0))
                if !retryable { throw error }
            }
            try await Task.sleep(for: .seconds(options.backoff * pow(2, Double(attempt))))
        }
        throw DuplexError(kind: .transport, detail: "no attempt was made", method: method, path: path)
    }

    private func once(_ request: URLRequest, method: String, path: String, secrets: [String]) async throws -> Answer {
        let data: Data
        let response: URLResponse
        do {
            (data, response) = try await session.data(for: request)
        } catch {
            if error is CancellationError { throw error }
            let name = (error as? URLError).map { "URLError \($0.code.rawValue)" } ?? String(describing: type(of: error))
            throw DuplexError(kind: .transport, detail: "could not reach the broker: \(name)", method: method, path: path)
        }
        guard let http = response as? HTTPURLResponse else {
            throw DuplexError(kind: .transport, detail: "the broker's answer was not HTTP", method: method, path: path)
        }
        var body = JSONValue.null
        if !data.isEmpty {
            if let parsed = try? JSONDecoder().decode(JSONValue.self, from: data) {
                body = parsed
            } else if http.statusCode >= 300 {
                body = .string(String(decoding: data, as: UTF8.self))
            } else {
                throw DuplexError(
                    kind: .transport, detail: "the broker's answer (\(http.statusCode)) was not JSON",
                    status: http.statusCode, method: method, path: path)
            }
        }
        if http.statusCode >= 300 {
            throw DuplexError.make(
                status: http.statusCode, body: body, method: method, path: path, secrets: secrets,
                retryAfter: http.value(forHTTPHeaderField: "Retry-After"))
        }
        return Answer(status: http.statusCode, data: body)
    }
}

extension Answer {
    func doc(_ what: String) throws -> Doc {
        guard data.object != nil else {
            throw DuplexError(kind: .usage, detail: "\(what): the broker's answer was not an object", status: status)
        }
        return data
    }

    func list(_ what: String) throws -> [Doc] {
        guard let items = data.array else {
            throw DuplexError(kind: .usage, detail: "\(what): the broker's answer was not a list", status: status)
        }
        return items
    }
}

func flag(_ value: Bool) -> String { value ? "1" : "0" }
