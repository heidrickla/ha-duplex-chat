import Foundation

#if canImport(FoundationNetworking)
    import FoundationNetworking
#endif

/// `WS /api/events`. Each message has a `type`: `ready`, `event` (with `event`), `subscribed` (with
/// `conversation_id` and the `seq` the replay reached), `error`, or `resync_required` (the client was too slow:
/// reconnect and subscribe again from each cursor). `messages` ends when the socket closes.
public final class LiveEvents: Sendable {
    private let task: URLSessionWebSocketTask
    private let session: URLSession
    /// The messages after `ready`, in order.
    public let messages: AsyncThrowingStream<Doc, Error>
    private let continuation: AsyncThrowingStream<Doc, Error>.Continuation

    private init(task: URLSessionWebSocketTask, session: URLSession) {
        self.task = task
        self.session = session
        (messages, continuation) = AsyncThrowingStream<Doc, Error>.makeStream()
    }

    static func connect(baseURL: String, token: String, timeout: TimeInterval) async throws -> LiveEvents {
        guard var components = URLComponents(string: baseURL) else {
            throw DuplexError(kind: .usage, detail: "not a valid baseURL")
        }
        components.scheme = components.scheme == "https" ? "wss" : "ws"
        components.percentEncodedPath += "/api/events"
        guard let url = components.url else { throw DuplexError(kind: .usage, detail: "not a valid baseURL") }
        var request = URLRequest(url: url, timeoutInterval: timeout)
        request.setValue("Bearer \(token)", forHTTPHeaderField: "authorization")
        let session = URLSession(configuration: .ephemeral)
        let task = session.webSocketTask(with: request)
        let live = LiveEvents(task: task, session: session)
        task.resume()
        let first: Doc
        do {
            first = try await live.receiveOne()
        } catch {
            live.close()
            // The handshake was refused or the broker was not reached; the request headers are not in the text.
            throw DuplexError(kind: .transport, detail: "could not open the live stream: \(type(of: error))")
        }
        guard first["type"].string == "ready" else {
            live.close()
            throw DuplexError(
                kind: .usage, detail: "the live stream did not start: \(first["detail"].string ?? first["type"].string ?? "closed")")
        }
        live.pump()
        return live
    }

    private func receiveOne() async throws -> Doc {
        let message = try await task.receive()
        let data: Data
        switch message {
        case .string(let text): data = Data(text.utf8)
        case .data(let bytes): data = bytes
        @unknown default: data = Data()
        }
        return (try? JSONDecoder().decode(JSONValue.self, from: data)) ?? ["type": "unknown"]
    }

    private func pump() {
        Task { [self] in
            do {
                while true { continuation.yield(try await receiveOne()) }
            } catch {
                continuation.finish()  // the socket closed
            }
        }
    }

    /// Replay the conversation's events after `after`, then keep streaming; `subscribed` ends the replay.
    public func subscribe(_ conversationId: String, after: Int = 0) async throws {
        let body: JSONValue = ["type": "subscribe", "conversation_id": .string(conversationId), "after": .int(after)]
        let text = String(decoding: try JSONEncoder().encode(body), as: UTF8.self)
        try await task.send(.string(text))
    }

    public func close() {
        task.cancel(with: .normalClosure, reason: nil)
        continuation.finish()
        session.invalidateAndCancel()
    }
}
