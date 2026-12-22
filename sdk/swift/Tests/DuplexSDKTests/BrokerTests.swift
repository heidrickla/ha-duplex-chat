import Foundation
import Testing

@testable import DuplexSDK

private func compact(_ id: String) -> String { id.replacingOccurrences(of: "-", with: "") }
private let wait = (timeout: 5.0, pollInterval: 0.1)

private func register(_ broker: BrokerProcess, _ title: String) async throws -> AgentClient {
    try await AgentClient.register(
        baseURL: broker.url, enrollmentToken: enrollmentToken, provider: "claude", nativeId: UUID().uuidString, title: title,
        workspace: "/work")
}

@Suite("against a real broker", .serialized, .enabled(if: brokerPython != nil || requireBroker))
struct BrokerTests {
    @Test func endToEnd() async throws {
        let python = try #require(brokerPython, "DUPLEX_BROKER_PYTHON names a Python with the broker installed")
        let broker = try BrokerProcess(python: python)
        defer { broker.stop() }
        try await broker.waitReady()
        try await registration(broker)
        try await messagesAndTasks(broker)
        try await service(broker)
        try await owner(broker)
    }

    func registration(_ broker: BrokerProcess) async throws {
        let alpha = try await register(broker, "reg-alpha")
        #expect(alpha.registration?.binding["title"].string == "reg-alpha")
        #expect(alpha.registration?.brokerVersion.isEmpty == false)
        let again = try AgentClient(baseURL: broker.url, token: alpha.token)
        #expect(try await again.binding()["id"].string == alpha.registration?.bindingId)
        await expectError(.unauthenticated, hiding: "wrong-enrollment") {
            _ = try await AgentClient.register(
                baseURL: broker.url, enrollmentToken: "wrong-enrollment", provider: "claude", nativeId: "x", title: "nope")
        }
        await expectError(.forbidden) { _ = try await AgentClient(baseURL: broker.url, token: "not-a-token").binding() }
    }

    func messagesAndTasks(_ broker: BrokerProcess) async throws {
        let owner = try await OwnerClient.enroll(baseURL: broker.url, pairingCode: pairingCode, deviceName: "sdk-test")
        let alpha = try await register(broker, "msg-alpha")
        let beta = try await register(broker, "msg-beta")
        let aId = try #require(alpha.registration?.bindingId)
        let bId = try #require(beta.registration?.bindingId)
        let group = try await owner.createGroup("sdk group", mode: .consult)
        let groupId = try #require(group["id"].string)
        for member in [aId, bId] { try await owner.addMember(groupId, bindingId: member) }
        let memberIds = try await alpha.members(groupId).compactMap { $0["id"].string }
        #expect(memberIds.contains(aId) && memberIds.contains(bId))

        let sent = try await alpha.send(groupId, "hello beta", recipients: [bId], clientMessageId: "sdk-hello")
        #expect(sent.created)
        #expect(sent.deliveries.first?["state"].string == "queued")
        let repeated = try await alpha.send(groupId, "hello beta", recipients: [bId], clientMessageId: "sdk-hello")
        #expect(!repeated.created && repeated.messageId == sent.messageId)
        await expectError(.conflict) {
            _ = try await alpha.send(groupId, "other words", recipients: [bId], clientMessageId: "sdk-hello")
        }

        #expect(try await alpha.receipts().isEmpty)
        let inbound = try #require(try await beta.receive(timeout: wait.timeout, pollInterval: wait.pollInterval))
        #expect(inbound.text == "hello beta")
        #expect(inbound.sender["title"].string == "msg-alpha")
        let receipts = try await alpha.receipts()
        #expect(receipts.map { [$0["recipient"].string ?? "", $0["state"].string ?? ""] } == [["msg-beta", "consumed"]])
        #expect(try await alpha.receipts().isEmpty)
        let detail = try await alpha.message(sent.messageId)
        #expect(detail["deliveries"][0]["delivery"]["state"].string == "consumed")
        let reply = try await beta.send(inbound.conversationId, "hello alpha", recipients: [aId], parentId: inbound.messageId)
        _ = try await beta.markResponded(inbound.deliveryId)
        let heard = try #require(try await alpha.receive(timeout: wait.timeout, pollInterval: wait.pollInterval))
        #expect(heard.text == "hello alpha" && heard.messageId == reply.messageId)
        let texts = try await alpha.history(groupId).filter { $0["type"].string == "message.accepted" }.compactMap {
            $0["payload"]["text"].string
        }
        #expect(Array(texts.suffix(2)) == ["hello beta", "hello alpha"])
        #expect(try await beta.receive() == nil)

        func delegate(_ criteria: String = "a number is reported") async throws -> Doc {
            try await alpha.taskDelegate(to: "msg-beta", task: "count the sessions", doneWhen: criteria, idempotencyKey: "count-1")
        }
        let task = try await delegate()
        #expect(try await delegate()["id"].string == task["id"].string)
        await expectError(.conflict) { _ = try await delegate("a list is reported") }
        await expectError(.invalid) {
            _ = try await alpha.taskDelegate(to: "msg-beta", task: "count", doneWhen: "done", idempotencyKey: " ")
        }
        let taskId = try #require(task["id"].string)
        let assignment = try #require(try await beta.receive(timeout: wait.timeout, pollInterval: wait.pollInterval))
        #expect(assignment.notice["kind"].string == "task_assigned" && assignment.notice["task_id"].string == taskId)
        #expect(try await beta.receive() == nil)
        let question = try await beta.taskAsk(taskId, question: "which sessions?")
        let asked = try #require(try await alpha.receive(timeout: wait.timeout, pollInterval: wait.pollInterval))
        #expect(asked.notice["kind"].string == "task_question")
        _ = try await alpha.taskAnswer(try #require(question["id"].string), answer: "all of them")
        let answered = try #require(try await beta.receive(timeout: wait.timeout, pollInterval: wait.pollInterval))
        #expect(answered.text.contains("all of them"))
        #expect(try await alpha.tasks(role: .requester).first?["status"].string == "working")
        _ = try await beta.taskReport(taskId, outcome: .done, result: "there are two")
        let finished = try await alpha.taskStatus(taskId)
        let replay = try await delegate()
        #expect(replay["id"].string == taskId && replay["result"].string == "there are two")
        #expect(
            [finished["status"].string, finished["outcome"].string, finished["result"].string]
                == ["result_available", "done", "there are two"])
        await expectError(.conflict) { _ = try await beta.taskReport(taskId, outcome: .done, result: "again") }
        let all = try await owner.tasks(open: false)
        #expect(all.contains { compact($0["id"].string ?? "") == compact(taskId) })

        let second = try await alpha.taskDelegate(to: "msg-beta", task: "a second job", doneWhen: "never")
        let cancelled = try await alpha.taskCancel(try #require(second["id"].string), reason: "not needed")
        #expect(cancelled["status"].string == "cancelled")
        await expectError(.invalid) { _ = try await alpha.taskDelegate(to: "no-such-session", task: "x", doneWhen: "y") }
    }

    func service(_ broker: BrokerProcess) async throws {
        let target = try await register(broker, "svc-target")
        let service = try ServiceClient(baseURL: broker.url, name: serviceName, token: serviceToken)
        let id = try #require(target.registration?.bindingId)
        #expect(try await service.sessions().contains { $0["id"].string == id })
        #expect(["active", "inactive", "unassigned"].contains(try await service.orchestrator()["state"].string ?? ""))

        let notice = try await service.notice(bindingId: id, text: "disk is at 80%", clientMessageId: "sdk-n1")
        #expect(notice.created && notice.doc["kind"].string == "notices")
        #expect(try await !service.notice(bindingId: id, text: "disk is at 80%", clientMessageId: "sdk-n1").created)
        #expect(try await target.notices().compactMap { $0["sender"].string } == [serviceName])
        let page = try await target.notices(from: serviceName)
        #expect(page["notices"].array?.compactMap { $0["text"].string } == ["[\(serviceName) status data] disk is at 80%"])

        let record = try await service.request(to: "svc-target", text: "what is the load?", clientMessageId: "sdk-r1")
        #expect(record.created && record.state == "queued")
        #expect(try await !service.request(to: "svc-target", text: "what is the load?", clientMessageId: "sdk-r1").created)
        do {
            _ = try await service.request(to: "nobody-here", text: "hello?")
            Issue.record("expected an error")
        } catch let error as DuplexError {
            #expect(error.kind == .invalid && error.code == "no_recipient")
        }

        let inbound = try #require(try await target.receive(timeout: wait.timeout, pollInterval: wait.pollInterval))
        #expect(inbound.sender["kind"].string == "service")
        #expect(inbound.text == "[\(serviceName) request] what is the load?")
        #expect(try await service.requestStatus("sdk-r1").state == "delivered")
        _ = try await target.send(inbound.conversationId, "load is low", parentId: inbound.messageId)
        let done = try await service.waitForAnswer("sdk-r1", timeout: wait.timeout, pollInterval: wait.pollInterval)
        #expect(done.answered && done.answerText == "load is low")
        await expectError(.invalid) { _ = try await service.request(bindingId: "svc-target", text: "wrong address") }
        #expect(try await service.request(bindingId: id, text: "check", clientMessageId: "sdk-exact").created)
        #expect(try await !service.request(bindingId: id, text: "check", clientMessageId: "sdk-exact").created)
        await expectError(.conflict) {
            _ = try await service.request(bindingId: "different", text: "check", clientMessageId: "sdk-exact")
        }
        #expect(try await target.receive(timeout: wait.timeout, pollInterval: wait.pollInterval) != nil)
        #expect(try await target.receive() == nil)
        await expectError(.notFound) { _ = try await service.requestStatus("never-sent") }
        await expectError(.unauthenticated) {
            _ = try await ServiceClient(baseURL: broker.url, name: serviceName, token: "wrong").sessions()
        }
        await expectError(.unauthenticated) {
            _ = try await ServiceClient(baseURL: broker.url, name: "other-name", token: serviceToken).sessions()
        }
    }

    func owner(_ broker: BrokerProcess) async throws {
        await expectError(.forbidden, hiding: "wrong-code") {
            _ = try await OwnerClient.enroll(baseURL: broker.url, pairingCode: "wrong-code")
        }
        let owner = try await OwnerClient.enroll(baseURL: broker.url, pairingCode: pairingCode, deviceName: "sdk-test")
        let target = try await register(broker, "owner-target")
        let id = try #require(target.registration?.bindingId)
        #expect(try await owner.sessions().contains { $0["id"].string == id })
        let direct = try await owner.openDirect(id)
        let directId = try #require(direct["id"].string)
        let first = try await owner.send(directId, "one", clientMessageId: "sdk-o1")
        #expect(first.created)
        #expect(try await !owner.send(directId, "one", clientMessageId: "sdk-o1").created)
        let cursor = try #require(try await owner.conversation(directId)["last_event_seq"].int)
        #expect(cursor >= 1)
        _ = try await owner.send(directId, "two")
        _ = try await owner.send(directId, "three")

        let replayed = try await owner.allEvents(directId, after: cursor).filter { $0["type"].string == "message.accepted" }
        #expect(replayed.compactMap { $0["payload"]["text"].string } == ["two", "three"])
        let lastReplayed = try #require(replayed.last?["seq"].int)
        #expect(try await owner.conversation(directId)["last_event_seq"].int ?? 0 >= lastReplayed)
        #expect(try await owner.message(first.messageId)["deliveries"][0]["to"].string == "owner-target")
        #expect(try await owner.search("three", conversationId: directId)["results"][0]["text"].string == "three")
        #expect(try await owner.conversations().contains { $0["id"].string == directId })
        #expect(try await owner.status()["sessions"].array?.isEmpty == false)

        let live = try await owner.live()
        var iterator = live.messages.makeAsyncIterator()
        try await live.subscribe(directId, after: cursor)
        var seqs: [Int] = []
        while let message = try await iterator.next() {
            if message["type"].string == "event", let seq = message["event"]["seq"].int { seqs.append(seq) }
            if message["type"].string == "subscribed" { break }
        }
        for event in replayed { #expect(seqs.contains(event["seq"].int ?? -1)) }
        _ = try await owner.send(directId, "four")
        while let message = try await iterator.next() {
            if message["type"].string == "event", message["event"]["type"].string == "message.accepted" {
                #expect((message["event"]["seq"].int ?? 0) > lastReplayed)
                break
            }
        }
        live.close()

        let old = await owner.token
        let fresh = try await owner.rotateToken()
        #expect(fresh != old)
        _ = try await owner.conversations()
        _ = try await OwnerClient(baseURL: broker.url, token: old).conversations()  // the grace period
        await expectError(.unauthenticated) {
            _ = try await OwnerClient(baseURL: broker.url, token: "not-a-device-token").conversations()
        }
    }
}

func expectError(
    _ kind: DuplexError.Kind, hiding secret: String? = nil, sourceLocation: SourceLocation = #_sourceLocation,
    _ body: () async throws -> Void
) async {
    do {
        try await body()
        Issue.record("expected a \(kind) error", sourceLocation: sourceLocation)
    } catch let error as DuplexError {
        #expect(error.kind == kind, sourceLocation: sourceLocation)
        if let secret { #expect(!error.description.contains(secret), sourceLocation: sourceLocation) }
    } catch {
        Issue.record("expected a DuplexError, got \(type(of: error))", sourceLocation: sourceLocation)
    }
}
