// The three clients against a real local broker process.
import assert from "node:assert/strict";
import { after, before, describe, it } from "node:test";
import {
  AgentClient,
  ConflictError,
  ForbiddenError,
  InvalidError,
  NotFoundError,
  OwnerClient,
  ServiceClient,
  UnauthenticatedError,
} from "../src/index.js";
import type { Doc } from "../src/index.js";
import { ENROLLMENT, PAIRING, SERVICE_NAME, SERVICE_TOKEN, brokerPython, startBroker } from "./broker.js";
import type { Broker } from "./broker.js";

const python = brokerPython();
const skip = python === undefined ? "the broker is not installed; set DUPLEX_BROKER_PYTHON" : false;
let broker: Broker;
let counter = 0;
const agent = (title: string) =>
  AgentClient.register(broker.url, ENROLLMENT, { provider: "claude", nativeId: `n-${Date.now()}-${counter++}`, title, workspace: "/work" });
const owner = () => OwnerClient.enroll(broker.url, PAIRING, { deviceName: "sdk-test" });
const compact = (id: unknown) => String(id).replaceAll("-", "");
const wait = { timeoutMs: 5000, pollIntervalMs: 100 };

describe("against a real broker", { skip }, () => {
  before(async () => {
    broker = await startBroker(python as string);
  });
  after(async () => {
    await broker?.stop();
  });

  it("registers, keeps the token, and refuses a wrong enrollment token", async () => {
    const alpha = await agent("reg-alpha");
    assert.equal(alpha.registration?.binding["title"], "reg-alpha");
    assert.ok(alpha.registration?.brokerVersion);
    const again = new AgentClient(broker.url, alpha.token);
    assert.equal((await again.binding())["id"], alpha.registration?.bindingId);
    await assert.rejects(
      AgentClient.register(broker.url, "wrong-enrollment", { provider: "claude", nativeId: "x", title: "nope" }),
      (e: Error) => e instanceof UnauthenticatedError && !e.message.includes("wrong-enrollment"),
    );
    await assert.rejects(new AgentClient(broker.url, "not-a-token").binding(), ForbiddenError);
  });

  it("two sessions exchange a message with receipts and a delegated task", async () => {
    const o = await owner();
    const alpha = await agent("msg-alpha");
    const beta = await agent("msg-beta");
    const aId = alpha.registration!.bindingId;
    const bId = beta.registration!.bindingId;
    const group = await o.createGroup("sdk group", "consult");
    for (const member of [aId, bId]) await o.addMember(group["id"], member);
    const memberIds = (await alpha.members(group["id"])).map((m) => m["id"]);
    assert.ok(memberIds.includes(aId) && memberIds.includes(bId));

    const sent = await alpha.send(group["id"], "hello beta", { recipients: [bId], clientMessageId: "sdk-hello" });
    assert.ok(sent.created);
    assert.equal(sent.deliveries[0]?.["state"], "queued");
    const repeat = await alpha.send(group["id"], "hello beta", { recipients: [bId], clientMessageId: "sdk-hello" });
    assert.ok(!repeat.created);
    assert.equal(repeat.message["id"], sent.message["id"]);
    await assert.rejects(alpha.send(group["id"], "other words", { recipients: [bId], clientMessageId: "sdk-hello" }), ConflictError);

    assert.deepEqual(await alpha.receipts(), []);
    const inbound = await beta.receive(wait);
    assert.equal(inbound?.text, "hello beta");
    assert.equal(inbound?.sender["title"], "msg-alpha");
    const receipts = await alpha.receipts();
    assert.deepEqual(receipts.map((r) => [r["recipient"], r["state"]]), [["msg-beta", "consumed"]]);
    assert.deepEqual(await alpha.receipts(), []);
    const detail = await alpha.message(sent.message["id"]);
    assert.equal(detail["deliveries"][0].delivery.state, "consumed");
    const reply = await beta.send(inbound!.conversationId, "hello alpha", { recipients: [aId], parentId: inbound!.messageId });
    await beta.markResponded(inbound!.deliveryId);
    const heard = await alpha.receive(wait);
    assert.equal(heard?.text, "hello alpha");
    assert.equal(heard?.messageId, reply.message["id"]);
    const texts = (await alpha.history(group["id"])).filter((e) => e["type"] === "message.accepted").map((e) => e["payload"].text);
    assert.deepEqual(texts.slice(-2), ["hello beta", "hello alpha"]);
    assert.equal(await beta.receive(), undefined);

    const delegate = (criteria = "a number is reported") =>
      alpha.taskDelegate("msg-beta", "count the sessions", criteria, { idempotencyKey: "count-1" });
    const task = await delegate();
    assert.equal((await delegate())["id"], task["id"]);
    await assert.rejects(delegate("a list is reported"), ConflictError);
    await assert.rejects(alpha.taskDelegate("msg-beta", "count", "done", { idempotencyKey: " " }), InvalidError);
    const assignment = await beta.receive(wait);
    assert.equal(assignment?.notice?.["kind"], "task_assigned");
    assert.equal(assignment?.notice?.["task_id"], task["id"]);
    assert.equal(await beta.receive(), undefined);
    const question = await beta.taskAsk(task["id"], "which sessions?");
    const asked = await alpha.receive(wait);
    assert.equal(asked?.notice?.["kind"], "task_question");
    await alpha.taskAnswer(question["id"], "all of them");
    const answered = await beta.receive(wait);
    assert.match(answered?.text ?? "", /all of them/);
    assert.equal((await alpha.tasks({ role: "requester" }))[0]?.["status"], "working");
    await beta.taskReport(task["id"], "done", "there are two");
    const finished = await alpha.taskStatus(task["id"]);
    const replay = await delegate();
    assert.equal(replay["id"], task["id"]);
    assert.equal(replay["result"], "there are two");
    assert.deepEqual([finished["status"], finished["outcome"], finished["result"]], ["result_available", "done", "there are two"]);
    await assert.rejects(beta.taskReport(task["id"], "done", "again"), ConflictError);
    assert.ok((await o.tasks({ open: false })).some((t) => compact(t["id"]) === compact(task["id"])));

    const second = await alpha.taskDelegate("msg-beta", "a second job", "never");
    assert.equal((await alpha.taskCancel(second["id"], "not needed"))["status"], "cancelled");
    await assert.rejects(alpha.taskDelegate("no-such-session", "x", "y"), InvalidError);
  });

  it("a service posts a notice and a request a session answers", async () => {
    const target = await agent("svc-target");
    const service = new ServiceClient(broker.url, SERVICE_NAME, SERVICE_TOKEN);
    const id = target.registration!.bindingId;
    assert.ok((await service.sessions()).some((s) => s["id"] === id));
    assert.ok(["active", "inactive", "unassigned"].includes((await service.orchestrator())["state"]));

    const notice = await service.notice(id, "disk is at 80%", { clientMessageId: "sdk-n1" });
    assert.ok(notice["created"]);
    assert.equal(notice["kind"], "notices");
    assert.ok(!(await service.notice(id, "disk is at 80%", { clientMessageId: "sdk-n1" }))["created"]);
    assert.deepEqual((await target.notices()).map((s) => s["sender"]), [SERVICE_NAME]);
    const page = await target.noticesFrom(SERVICE_NAME);
    assert.deepEqual(page["notices"].map((n: Doc) => n["text"]), [`[${SERVICE_NAME} status data] disk is at 80%`]);

    const record = await service.request("svc-target", "what is the load?", { clientMessageId: "sdk-r1" });
    assert.ok(record.created);
    assert.equal(record.state, "queued");
    assert.ok(!(await service.request("svc-target", "what is the load?", { clientMessageId: "sdk-r1" })).created);
    await assert.rejects(service.request("nobody-here", "hello?"), (e: InvalidError) => e.code === "no_recipient");

    const inbound = await target.receive(wait);
    assert.equal(inbound?.sender["kind"], "service");
    assert.equal(inbound?.text, `[${SERVICE_NAME} request] what is the load?`);
    assert.equal((await service.requestStatus("sdk-r1")).state, "delivered");
    await target.send(inbound!.conversationId, "load is low", { parentId: inbound!.messageId });
    const done = await service.waitForAnswer("sdk-r1", wait);
    assert.ok(done.answered);
    assert.equal(done.answer?.["text"], "load is low");
    await assert.rejects(service.requestBinding("svc-target", "wrong address"), InvalidError);
    const exact = { clientMessageId: "sdk-exact" };
    assert.ok((await service.requestBinding(id, "check", exact)).created);
    assert.ok(!(await service.requestBinding(id, "check", exact)).created);
    await assert.rejects(service.requestBinding("different", "check", exact), ConflictError);
    assert.ok(await target.receive(wait));
    assert.equal(await target.receive(), undefined);
    await assert.rejects(service.requestStatus("never-sent"), NotFoundError);
    await assert.rejects(new ServiceClient(broker.url, SERVICE_NAME, "wrong").sessions(), UnauthenticatedError);
    await assert.rejects(new ServiceClient(broker.url, "other-name", SERVICE_TOKEN).sessions(), UnauthenticatedError);
  });

  it("the owner pairs, reads the conversation and replays events after a cursor", async () => {
    await assert.rejects(OwnerClient.enroll(broker.url, "wrong-code"), (e: Error) => e instanceof ForbiddenError && !e.message.includes("wrong-code"));
    const o = await owner();
    const target = await agent("owner-target");
    const id = target.registration!.bindingId;
    assert.ok((await o.sessions()).some((s) => s["id"] === id));
    const direct = await o.openDirect(id);
    const first = await o.send(direct["id"], "one", { clientMessageId: "sdk-o1" });
    assert.ok(first.created);
    assert.ok(!(await o.send(direct["id"], "one", { clientMessageId: "sdk-o1" })).created);
    const cursor: number = (await o.conversation(direct["id"]))["last_event_seq"];
    assert.ok(cursor >= 1);
    await o.send(direct["id"], "two");
    await o.send(direct["id"], "three");

    const replayed: Doc[] = [];
    for await (const event of o.iterEvents(direct["id"], { after: cursor })) if (event["type"] === "message.accepted") replayed.push(event);
    assert.deepEqual(replayed.map((e) => e["payload"].text), ["two", "three"]);
    assert.ok((await o.conversation(direct["id"]))["last_event_seq"] >= replayed[1]!["seq"]);
    assert.equal((await o.message(first.message["id"]))["deliveries"][0].to, "owner-target");
    assert.equal((await o.search({ q: "three", conversationId: direct["id"] }))["results"][0].text, "three");
    assert.ok((await o.conversations()).some((c) => c["id"] === direct["id"]));
    assert.ok((await o.status())["sessions"].length > 0);

    const live = await o.live();
    try {
      live.subscribe(direct["id"], cursor);
      const seqs: number[] = [];
      for await (const message of live) {
        if (message["type"] === "event") seqs.push(message["event"].seq);
        if (message["type"] === "subscribed") break;
      }
      for (const e of replayed) assert.ok(seqs.includes(e["seq"]));
      await o.send(direct["id"], "four");
      for await (const message of live) {
        if (message["type"] === "event" && message["event"].type === "message.accepted") {
          assert.ok(message["event"].seq > replayed[1]!["seq"]);
          break;
        }
      }
    } finally {
      live.close();
    }

    const old = o.token;
    const fresh = await o.rotateToken();
    assert.notEqual(fresh, old);
    assert.ok(Array.isArray(await o.conversations()));
    assert.ok(Array.isArray(await new OwnerClient(broker.url, old).conversations()));
    await assert.rejects(new OwnerClient(broker.url, "not-a-device-token").conversations(), UnauthenticatedError);
  });
});
