// Error mapping, redaction and retries, against a stub server that answers what each test queues.
import assert from "node:assert/strict";
import { createServer } from "node:http";
import type { Server } from "node:http";
import { after, before, beforeEach, describe, it } from "node:test";
import {
  AgentClient,
  ConflictError,
  DuplexError,
  ForbiddenError,
  InvalidError,
  NotFoundError,
  OwnerClient,
  RateLimitedError,
  ServerError,
  ServiceClient,
  TransportError,
  UnauthenticatedError,
} from "../src/index.js";
import { Transport } from "../src/http.js";

const TOKEN = "tok-secret-value-123";

interface Seen {
  method: string;
  path: string;
  auth: string | undefined;
  body: any;
}
type Scripted = { status: number; payload: unknown; headers: Record<string, string> };

let server: Server;
let url: string;
let script: Scripted[] = [];
let seen: Seen[] = [];

function queue(status: number, payload: unknown = null, headers: Record<string, string> = {}): void {
  script.push({ status, payload, headers });
}

before(async () => {
  server = createServer((request, response) => {
    const chunks: Buffer[] = [];
    request.on("data", (c: Buffer) => chunks.push(c));
    request.on("end", () => {
      const raw = Buffer.concat(chunks).toString();
      seen.push({ method: request.method ?? "", path: request.url ?? "", auth: request.headers.authorization, body: raw ? JSON.parse(raw) : null });
      const next = script.shift() ?? { status: 200, payload: {}, headers: {} };
      const text = next.payload === null ? "" : JSON.stringify(next.payload);
      response.writeHead(next.status, { ...next.headers, "content-length": Buffer.byteLength(text) });
      response.end(text);
    });
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const address = server.address();
  url = `http://127.0.0.1:${typeof address === "object" && address ? address.port : 0}`;
});
after(() => new Promise<void>((resolve) => server.close(() => resolve())));
beforeEach(() => {
  script = [];
  seen = [];
});

describe("errors", () => {
  const cases: [number, new (...a: any[]) => DuplexError][] = [
    [401, UnauthenticatedError],
    [403, ForbiddenError],
    [404, NotFoundError],
    [409, ConflictError],
    [422, InvalidError],
    [500, ServerError],
  ];
  for (const [status, Class] of cases) {
    it(`${status} is ${Class.name} with the broker's code and detail`, async () => {
      queue(status, { error: "some_code", detail: "the reason" });
      const owner = new OwnerClient(url, TOKEN, { retries: 0 });
      await assert.rejects(owner.conversations(), (error: DuplexError) => {
        assert.ok(error instanceof Class);
        assert.equal(error.status, status);
        assert.equal(error.code, "some_code");
        assert.equal(error.detail, "the reason");
        assert.match(error.message, /the reason/);
        return true;
      });
    });
  }

  it("reads 400 and validation lists", async () => {
    queue(400, { detail: "bad json" });
    queue(422, { detail: [{ loc: ["body", "title"], msg: "Field required", type: "missing" }] });
    const owner = new OwnerClient(url, TOKEN, { retries: 0 });
    await assert.rejects(owner.conversations(), (e: DuplexError) => e.status === 400 && e.code === "bad_request");
    await assert.rejects(owner.createGroup(""), (e: DuplexError) => e instanceof InvalidError && e.detail === "title: Field required");
  });

  it("never lets a token the broker echoes reach the error", async () => {
    queue(403, { error: "forbidden", detail: `bad token ${TOKEN} for you` });
    await assert.rejects(new AgentClient(url, TOKEN, { retries: 0 }).binding(), (e: DuplexError) => {
      assert.ok(!e.message.includes(TOKEN) && !e.detail.includes(TOKEN) && !JSON.stringify(e).includes(TOKEN));
      return true;
    });
  });

  it("keeps the token out of inspection and JSON", () => {
    for (const client of [new AgentClient(url, TOKEN), new OwnerClient(url, TOKEN), new ServiceClient(url, "svc", TOKEN)]) {
      assert.ok(!JSON.stringify(client).includes(TOKEN));
      assert.ok(!String((client as any)[Symbol.for("nodejs.util.inspect.custom")]()).includes(TOKEN));
      assert.ok(!Object.values(client).some((v) => v === TOKEN));
    }
  });

  it("maps an unreachable broker to TransportError without the token", async () => {
    const owner = new OwnerClient("http://127.0.0.1:9", TOKEN, { retries: 0, timeoutMs: 2000 });
    await assert.rejects(owner.conversations(), (e: DuplexError) => e instanceof TransportError && e.status === undefined && !e.message.includes(TOKEN));
  });

  it("carries Retry-After on 429", async () => {
    queue(429, { error: "too_many_requests", detail: "slow" }, { "Retry-After": "120" });
    await assert.rejects(new ServiceClient(url, "svc", TOKEN, { retries: 0 }).request("x", "y"), (e: RateLimitedError) => e.retryAfter === 120);
  });
});

describe("transport", () => {
  it("replays a keyed task with identical inputs and never falls back to unkeyed creation", async () => {
    const agent = new AgentClient(url, TOKEN, { retries: 1, backoffMs: 5 });
    queue(503, { detail: "restarting" });
    queue(200, { id: "first" });
    const replay = await agent.taskDelegate("worker", "task", "done", {
      parentTaskId: "parent", mode: "queue", idempotencyKey: "job",
    });
    assert.equal(replay["id"], "first");
    assert.equal(seen.length, 2);
    assert.deepEqual(seen[0], seen[1]);
    assert.equal(seen[0]?.path, "/api/adapter/tasks/keyed");
    assert.deepEqual(seen[0]?.body, {
      to: "worker", task: "task", done_when: "done", parent_task_id: "parent", mode: "queue", idempotency_key: "job",
    });
    queue(404, { detail: "old broker" });
    await assert.rejects(agent.taskDelegate("worker", "task", "done", { idempotencyKey: "other" }), NotFoundError);
    queue(503, { detail: "restarting" });
    await assert.rejects(agent.taskDelegate("worker", "task", "done"), ServerError);
    assert.equal(seen.length, 4);
    assert.equal(seen[3]?.path, "/api/adapter/tasks");
    assert.ok(!("idempotency_key" in seen[3]?.body));
  });

  it("retries reads and keyed writes, never an unkeyed write", async () => {
    const http = new Transport(url, TOKEN, { retries: 2, backoffMs: 5 });
    queue(503, { detail: "restarting" });
    queue(200, { ok: true });
    assert.deepEqual((await http.request("GET", "/x")).data, { ok: true });
    queue(503, { detail: "restarting" });
    queue(201, { ok: true });
    assert.equal((await http.request("POST", "/y", { body: {}, idempotent: true })).status, 201);
    queue(503, { detail: "restarting" });
    await assert.rejects(http.request("POST", "/z", { body: {} }), ServerError);
    assert.equal(seen.length, 5);
  });

  it("does not follow a redirect, so the token stays put", async () => {
    queue(302, null, { Location: "http://127.0.0.1:9/elsewhere" });
    await assert.rejects(new OwnerClient(url, TOKEN, { retries: 0 }).conversations(), (e: DuplexError) => e.status === 302);
    assert.equal(seen.length, 1);
  });

  it("sends the bearer in the header, and an id cannot leave its route", async () => {
    queue(200, { id: "a" });
    const owner = new OwnerClient(url, TOKEN);
    await owner.conversation("abc-123");
    assert.equal(seen[0]?.auth, `Bearer ${TOKEN}`);
    assert.equal(seen[0]?.path, "/api/conversations/abc-123");
    for (const bad of ["a/../b", "..", ".", "a?x=1", "a b", "", "a#b", "%2e%2e"]) {
      await assert.rejects(owner.conversation(bad), /path segment/);
    }
    assert.equal(seen.length, 1);
  });

  it("refuses a bad base URL without echoing credentials", () => {
    for (const bad of ["localhost:8790", "http://user:pw@host/", "ftp://host"]) {
      assert.throws(
        () => new OwnerClient(bad, TOKEN),
        (e: Error) => /baseUrl/.test(e.message) && !e.message.includes("pw"),
      );
    }
  });

  it("makes a key, reports created, and honours a given key", async () => {
    queue(201, { message: { id: "m" }, deliveries: [] });
    queue(200, { message: { id: "m" }, deliveries: [], reaches: "the owner alone" });
    const agent = new AgentClient(url, TOKEN);
    const first = await agent.send("c", "hi", { clientMessageId: "fixed" });
    const again = await agent.send("c", "hi", { clientMessageId: "fixed" });
    assert.ok(first.created && !again.created);
    assert.equal(again.reaches, "the owner alone");
    assert.equal(seen[0]?.body.client_message_id, "fixed");
    queue(201, { message: { id: "n" } });
    await agent.send("c", "other");
    assert.equal(String(seen[2]?.body.client_message_id).length, 32);
  });
});
