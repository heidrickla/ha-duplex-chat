import Foundation
import Testing

@testable import DuplexSDK

@Suite("transport and errors")
struct TransportTests {
    let token = "tok-secret-value-123"

    @Test func eachStatusHasItsKindAndTheBrokersCodeAndDetail() {
        let cases: [(Int, DuplexError.Kind)] = [
            (400, .badRequest), (401, .unauthenticated), (403, .forbidden), (404, .notFound), (409, .conflict),
            (410, .gone), (422, .invalid), (429, .rateLimited), (500, .server), (418, .other),
        ]
        for (status, kind) in cases {
            let body: JSONValue = ["error": "some_code", "detail": "the reason"]
            let error = DuplexError.make(status: status, body: body, method: "GET", path: "/x", secrets: [], retryAfter: nil)
            #expect(error.kind == kind)
            #expect(error.status == status)
            #expect(error.code == "some_code")
            #expect(error.detail == "the reason")
            #expect(error.description.contains("the reason"))
        }
    }

    @Test func validationListsAndMissingCodesAreRead() {
        let list: JSONValue = ["detail": [["loc": ["body", "title"], "msg": "Field required", "type": "missing"]]]
        let invalid = DuplexError.make(status: 422, body: list, method: "POST", path: "/x", secrets: [], retryAfter: nil)
        #expect(invalid.detail == "title: Field required")
        #expect(invalid.code == "invalid")
        let limited = DuplexError.make(status: 429, body: ["detail": "slow"], method: "POST", path: "/x", secrets: [], retryAfter: "120")
        #expect(limited.retryAfter == 120 && limited.code == "too_many_requests")
    }

    @Test func aTokenTheBrokerEchoesNeverReachesTheError() {
        let body: JSONValue = ["error": "forbidden", "detail": .string("bad token \(token) for you")]
        let error = DuplexError.make(status: 403, body: body, method: "GET", path: "/x", secrets: [token], retryAfter: nil)
        #expect(!error.description.contains(token) && !error.detail.contains(token))
    }

    @Test func clientsDoNotShowTheirTokenWhenPrinted() async throws {
        let agent = try AgentClient(baseURL: "http://127.0.0.1:1", token: token)
        let owner = try OwnerClient(baseURL: "http://127.0.0.1:1", token: token)
        let service = try ServiceClient(baseURL: "http://127.0.0.1:1", name: "svc", token: token)
        for text in [String(describing: agent), String(describing: owner), String(describing: service), "\(agent)", "\(service)"] {
            #expect(!text.contains(token))
        }
    }

    @Test func aBadBaseURLIsRefusedWithoutEchoingCredentials() {
        for bad in ["localhost:8790", "http://user:pw@host/", "ftp://host", ""] {
            #expect {
                _ = try OwnerClient(baseURL: bad, token: token)
            } throws: { error in
                guard let error = error as? DuplexError else { return false }
                return error.kind == .usage && !error.description.contains("pw")
            }
        }
    }

    @Test func anUnreachableBrokerIsATransportErrorWithoutTheToken() async throws {
        let owner = try OwnerClient(baseURL: "http://127.0.0.1:9", token: token, options: ClientOptions(timeout: 2, retries: 0))
        do {
            _ = try await owner.conversations()
            Issue.record("expected an error")
        } catch let error as DuplexError {
            #expect(error.kind == .transport && error.status == nil)
            #expect(!error.description.contains(token))
        }
    }

    @Test func anIdCannotLeaveItsRoute() throws {
        #expect(try segment("abc-123") == "abc-123")
        for bad in ["a/../b", "..", ".", "a?x=1", "a b", "", "a#b", "%2e%2e"] {
            #expect(throws: DuplexError.self) { _ = try segment(bad) }
        }
    }

    @Test(.enabled(if: brokerPython != nil || requireBroker))
    func keyedTasksRetryWithTheSameInputsAndNeverDowngrade() async throws {
        let stub = try StubProcess(python: #require(brokerPython))
        defer { stub.stop() }
        let options = ClientOptions(timeout: 5, retries: 1, backoff: 0.01)
        let agent = try AgentClient(baseURL: stub.url, token: token, options: options)
        let replay = try await agent.taskDelegate(
            to: "worker", task: "task", doneWhen: "done", parentTaskId: "parent", mode: .queue, idempotencyKey: "job")
        #expect(replay["id"].string == "first")
        await expectError(.notFound) {
            _ = try await agent.taskDelegate(to: "worker", task: "task", doneWhen: "done", idempotencyKey: "other")
        }
        await expectError(.server) { _ = try await agent.taskDelegate(to: "worker", task: "task", doneWhen: "done") }
        let transport = try Transport(baseURL: stub.url, options: options)
        let seen = try await transport.request("GET", "/seen", token: token)
        let calls = try #require(seen.data["delegations"].array)
        try #require(calls.count == 4)
        let keyed: JSONValue = ["/api/adapter/tasks/keyed", [
            "to": "worker", "task": "task", "done_when": "done", "parent_task_id": "parent",
            "mode": "queue", "idempotency_key": "job",
        ]]
        #expect(calls[0] == keyed && calls[1] == keyed)
        #expect(calls[3] == ["/api/adapter/tasks", ["to": "worker", "task": "task", "done_when": "done", "mode": "auto"]])
    }

    @Test(.enabled(if: brokerPython != nil || requireBroker))
    func redirectsAreNotFollowedRetriesRepeatSafeCallsAndEchoedTokensAreCut() async throws {
        let python = try #require(brokerPython)
        let stub = try StubProcess(python: python)
        defer { stub.stop() }
        let options = ClientOptions(timeout: 5, retries: 2, backoff: 0.01)
        let service = try ServiceClient(baseURL: stub.url, name: "svc", token: token, options: options)
        // The stub answers a 403 that echoes the bearer back; the SDK cuts it out.
        do {
            _ = try await service.sessions()
            Issue.record("expected an error")
        } catch let error as DuplexError {
            #expect(error.kind == .forbidden)
            #expect(!error.description.contains(token))
        }
        // A GET that fails with 503 once is repeated, and a redirect is an error with the token sent only once.
        let transport = try Transport(baseURL: stub.url, options: options)
        let flaky = try await transport.request("GET", "/flaky", token: token)
        #expect(flaky.data["ok"].bool == true)
        do {
            _ = try await transport.request("GET", "/redirect", token: token)
            Issue.record("expected an error")
        } catch let error as DuplexError {
            #expect(error.status == 302)
        }
        let seen = try await transport.request("GET", "/seen", token: token)
        #expect(seen.data["count"].int == 5)  // the 403 once, the 503 and its repeat, the redirect, this call
    }
}
