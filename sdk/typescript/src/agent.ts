import { Transport, expectDoc, expectList, newMessageId, segment } from "./http.js";
import type { ClientOptions, Doc } from "./http.js";

export type SendMode = "auto" | "queue" | "steer" | "restart";
export type TurnState = "busy" | "idle" | "waiting" | "unknown";
export type DeliveryState =
  | "queued"
  | "dispatching"
  | "accepted"
  | "consumed"
  | "responded"
  | "cancelled"
  | "failed"
  | "uncertain";

export const DEFAULT_CAPABILITIES = { tasks: true, send_modes: ["auto", "queue"] };

export interface Registration {
  binding: Doc;
  bindingId: string;
  ownerId: string;
  ownerName: string;
  brokerVersion: string;
}

/** One message handed to the session: the delivery that carries it, the message and its conversation. */
export class Inbound {
  constructor(
    readonly delivery: Doc,
    readonly message: Doc,
    readonly conversation: Doc,
  ) {}
  get deliveryId(): string {
    return String(this.delivery["id"]);
  }
  get messageId(): string {
    return String(this.message["id"]);
  }
  get conversationId(): string {
    return String(this.message["conversation_id"]);
  }
  get text(): string {
    return String(this.message["text"]);
  }
  /** The envelope's `from`: kind `user` is the owner, `service` a named service, `binding` another session. */
  get sender(): Doc {
    return (this.message["from"] as Doc | undefined) ?? {};
  }
  /** A task notice's `kind`, `task_id` and, for a question, `question_id`. */
  get notice(): Doc | undefined {
    return this.message["notice"] as Doc | undefined;
  }
}

/** A posted message. `created` is false when the same `client_message_id` was posted before. */
export interface SendResult {
  created: boolean;
  message: Doc;
  deliveries: Doc[];
  raw: Doc;
  /** Set when only the owner reads the post. */
  reaches: string | undefined;
}

export interface SendOptions {
  recipients?: string[];
  parentId?: string;
  mode?: SendMode;
  /** The idempotency key; a fresh one is made when omitted. */
  clientMessageId?: string;
}

export interface RegisterOptions extends ClientOptions {
  provider: string;
  nativeId: string;
  title: string;
  workspace?: string;
  endpointRef?: string;
  capabilities?: Doc;
  /** The token this session was given, to register it again. */
  currentToken?: string;
  adapter?: Doc;
}

export function sendResult(answer: { status: number; data: unknown }, what: string): SendResult {
  const raw = expectDoc(answer, what);
  return {
    created: answer.status === 201,
    message: raw["message"] as Doc,
    deliveries: (raw["deliveries"] as Doc[] | undefined) ?? [],
    raw,
    reaches: typeof raw["reaches"] === "string" ? raw["reaches"] : undefined,
  };
}

export function sendBody(text: string, options: SendOptions): Doc {
  const body: Doc = { client_message_id: options.clientMessageId ?? newMessageId(), text, mode: options.mode ?? "auto" };
  if (options.recipients !== undefined) body["recipients"] = options.recipients;
  if (options.parentId !== undefined) body["parent_id"] = options.parentId;
  return body;
}

/**
 * A session's connection to the broker, with the per-binding token it got at registration.
 *
 *     const agent = await AgentClient.register(url, enrollmentToken, { provider: "claude", nativeId: "job-7", title: "job seven" });
 *     keep(agent.token); // to come back with new AgentClient(url, token)
 */
export class AgentClient {
  readonly #http: Transport;
  #turnSeq = 0;
  registration: Registration | undefined;

  constructor(baseUrl: string, token: string, options: ClientOptions = {}) {
    this.#http = new Transport(baseUrl, token, options);
  }

  toJSON(): Doc {
    return { baseUrl: this.#http.baseUrl };
  }

  [Symbol.for("nodejs.util.inspect.custom")](): string {
    return `AgentClient { baseUrl: '${this.#http.baseUrl}' }`;
  }

  get baseUrl(): string {
    return this.#http.baseUrl;
  }

  /** The per-binding token. Keep it to come back as this session; never log it. */
  get token(): string {
    return this.#http.token ?? "";
  }

  /**
   * Present the enrollment token once and keep the binding's token. Registering again with the same
   * `nativeId` needs `currentToken`, or the owner's release.
   */
  static async register(baseUrl: string, enrollmentToken: string, options: RegisterOptions): Promise<AgentClient> {
    const http = new Transport(baseUrl, undefined, { ...options, retries: 0 });
    const body: Doc = {
      provider: options.provider,
      native_id: options.nativeId,
      title: options.title,
      workspace: options.workspace ?? "",
      endpoint_ref: options.endpointRef ?? "",
      capabilities: options.capabilities ?? DEFAULT_CAPABILITIES,
      current_token: options.currentToken ?? "",
    };
    if (options.adapter !== undefined) body["adapter"] = options.adapter;
    const doc = expectDoc(await http.request("POST", "/api/adapter/register", { body, token: enrollmentToken }), "register");
    const agent = new AgentClient(baseUrl, String(doc["token"]), options);
    const binding = doc["binding"] as Doc;
    agent.registration = {
      binding,
      bindingId: String(binding["id"]),
      ownerId: String(doc["owner_id"] ?? ""),
      ownerName: String(doc["owner_name"] ?? ""),
      brokerVersion: String(doc["broker_version"] ?? ""),
    };
    return agent;
  }

  // The session

  async binding(): Promise<Doc> {
    return expectDoc(await this.#http.request("GET", "/api/adapter/binding"), "binding");
  }

  async heartbeat(): Promise<void> {
    await this.#http.request("POST", "/api/adapter/heartbeat", { idempotent: true });
  }

  async retitle(title: string): Promise<Doc> {
    return expectDoc(await this.#http.request("POST", "/api/adapter/title", { body: { title }, idempotent: true }), "retitle");
  }

  /** Report the turn state; the client raises the reading's `seq` itself. */
  async setTurn(state: TurnState, waitingFor: string | null = null): Promise<Doc> {
    this.#turnSeq += 1;
    const body = { state, waiting_for: waitingFor, seq: this.#turnSeq };
    return expectDoc(await this.#http.request("POST", "/api/adapter/turn", { body, idempotent: true }), "turn");
  }

  // Receiving

  /** Take the next delivery, left `dispatching`. Undefined when nothing waits. */
  async claim(): Promise<Inbound | undefined> {
    const answer = await this.#http.request("POST", "/api/adapter/claim");
    if (answer.status === 204 || answer.data === null) return undefined;
    const doc = expectDoc(answer, "claim");
    if (!("delivery" in doc)) return undefined; // a re-wake of a delivery already in flight
    return new Inbound(doc["delivery"] as Doc, doc["message"] as Doc, doc["conversation"] as Doc);
  }

  /**
   * The next message, waiting up to `timeoutMs` for one. With `markRead` (the default) the delivery goes to
   * `accepted` and `consumed` at once: the read receipt the sender gets.
   */
  async receive(options: { timeoutMs?: number; pollIntervalMs?: number; markRead?: boolean } = {}): Promise<Inbound | undefined> {
    const deadline = Date.now() + (options.timeoutMs ?? 0);
    const interval = options.pollIntervalMs ?? 1000;
    for (;;) {
      const inbound = await this.claim();
      if (inbound !== undefined) {
        if (options.markRead ?? true) await this.markRead(inbound.deliveryId);
        return inbound;
      }
      const remaining = deadline - Date.now();
      if (remaining <= 0) return undefined;
      await new Promise((resolve) => setTimeout(resolve, Math.min(interval, remaining)));
    }
  }

  async deliveryState(deliveryId: string, state: DeliveryState, reason?: string): Promise<Doc> {
    const body: Doc = { state };
    if (reason !== undefined) body["reason"] = reason;
    const path = `/api/adapter/deliveries/${segment(deliveryId)}/state`;
    return expectDoc(await this.#http.request("POST", path, { body, idempotent: true }), "delivery state");
  }

  /** Accept and consume a delivery: the sender's read receipt. */
  async markRead(deliveryId: string): Promise<Doc> {
    await this.deliveryState(deliveryId, "accepted");
    return this.deliveryState(deliveryId, "consumed");
  }

  async markResponded(deliveryId: string): Promise<Doc> {
    return this.deliveryState(deliveryId, "responded");
  }

  /** This session's own deliveries in the given states, to pick up after a restart. */
  async deliveries(...states: DeliveryState[]): Promise<Doc[]> {
    return expectList(await this.#http.request("GET", "/api/adapter/deliveries", { query: { state: states.join(",") } }), "deliveries");
  }

  /** Read receipts for this session's messages since the last call, each reported once. */
  async receipts(): Promise<Doc[]> {
    return expectList(await this.#http.request("POST", "/api/adapter/receipts"), "receipts");
  }

  // Sending and reading history

  /**
   * Post into a conversation. `clientMessageId` is the idempotency key: repeat a call with the same one and the
   * broker answers with the first post instead of posting again.
   */
  async send(conversationId: string, text: string, options: SendOptions = {}): Promise<SendResult> {
    const body = { conversation_id: conversationId, ...sendBody(text, options) };
    return sendResult(await this.#http.request("POST", "/api/adapter/messages", { body, idempotent: true }), "send");
  }

  async conversations(): Promise<Doc[]> {
    return expectList(await this.#http.request("GET", "/api/adapter/conversations"), "conversations");
  }

  async conversation(conversationId: string): Promise<Doc> {
    return expectDoc(await this.#http.request("GET", `/api/adapter/conversations/${segment(conversationId)}`), "conversation");
  }

  async members(conversationId: string): Promise<Doc[]> {
    const found = (await this.conversation(conversationId))["members"];
    return Array.isArray(found) ? (found as Doc[]) : [];
  }

  /** A message with its deliveries (state and who has read it) and events. */
  async message(messageId: string): Promise<Doc> {
    return expectDoc(await this.#http.request("GET", `/api/adapter/messages/${segment(messageId)}`), "message");
  }

  /** Events in a conversation after sequence `after`, oldest first (at most 500 a call). */
  async history(conversationId: string, options: { after?: number; limit?: number } = {}): Promise<Doc[]> {
    const path = `/api/adapter/conversations/${segment(conversationId)}/events`;
    const query = { after: options.after ?? 0, limit: options.limit ?? 100 };
    return expectList(await this.#http.request("GET", path, { query }), "history");
  }

  // Notices

  /** Each sender that posts notices to this session, with its counts; nothing is marked read. */
  async notices(): Promise<Doc[]> {
    const senders = expectDoc(await this.#http.request("GET", "/api/adapter/notices"), "notices")["senders"];
    return Array.isArray(senders) ? (senders as Doc[]) : [];
  }

  /** One sender's notices, oldest first; what is returned is marked read. */
  async noticesFrom(sender: string, options: { after?: number; limit?: number } = {}): Promise<Doc> {
    const query = { after: options.after, limit: options.limit ?? 50 };
    return expectDoc(await this.#http.request("GET", `/api/adapter/notices/${segment(sender)}`, { query }), "notices");
  }

  // Tasks: the names of the `bridge_task_*` tools

  /** Delegate by ID or exact title. Both sessions need the tasks capability.
   * Reuse a key with identical inputs from the same binding to recover a lost reply.
   * Without a key the client sends once.
   */
  async taskDelegate(
    to: string,
    task: string,
    doneWhen: string,
    options: { parentTaskId?: string; mode?: SendMode; idempotencyKey?: string } = {},
  ): Promise<Doc> {
    const body: Doc = { to, task, done_when: doneWhen, mode: options.mode ?? "auto" };
    if (options.parentTaskId !== undefined) body["parent_task_id"] = options.parentTaskId;
    const keyed = options.idempotencyKey !== undefined;
    if (keyed) body["idempotency_key"] = options.idempotencyKey;
    const path = keyed ? "/api/adapter/tasks/keyed" : "/api/adapter/tasks";
    return expectDoc(await this.#http.request("POST", path, { body, idempotent: keyed }), "taskDelegate");
  }

  async tasks(options: { role?: "requester" | "assignee" | "both"; open?: boolean } = {}): Promise<Doc[]> {
    const query = { role: options.role ?? "both", open: options.open ?? true };
    return expectList(await this.#http.request("GET", "/api/adapter/tasks", { query }), "tasks");
  }

  /** The task with its children, open questions and, once ended, its result. */
  async taskStatus(taskId: string): Promise<Doc> {
    return expectDoc(await this.#http.request("GET", `/api/adapter/tasks/${segment(taskId)}`), "taskStatus");
  }

  async taskReport(taskId: string, outcome: "done" | "failed", result: string): Promise<Doc> {
    const path = `/api/adapter/tasks/${segment(taskId)}/report`;
    return expectDoc(await this.#http.request("POST", path, { body: { outcome, result } }), "taskReport");
  }

  async taskAsk(taskId: string, question: string): Promise<Doc> {
    const path = `/api/adapter/tasks/${segment(taskId)}/questions`;
    return expectDoc(await this.#http.request("POST", path, { body: { question } }), "taskAsk");
  }

  async taskAnswer(questionId: string, answer: string): Promise<Doc> {
    const path = `/api/adapter/questions/${segment(questionId)}/answer`;
    return expectDoc(await this.#http.request("POST", path, { body: { answer } }), "taskAnswer");
  }

  async taskWithdraw(questionId: string): Promise<Doc> {
    return expectDoc(await this.#http.request("POST", `/api/adapter/questions/${segment(questionId)}/withdraw`), "taskWithdraw");
  }

  async taskCancel(taskId: string, reason?: string): Promise<Doc> {
    const path = `/api/adapter/tasks/${segment(taskId)}/cancel`;
    const options = reason !== undefined ? { body: { reason } } : {};
    return expectDoc(await this.#http.request("POST", path, options), "taskCancel");
  }
}
