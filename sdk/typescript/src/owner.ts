import { sendBody, sendResult } from "./agent.js";
import type { SendOptions, SendResult } from "./agent.js";
import { Transport, expectDoc, expectList, segment } from "./http.js";
import type { ClientOptions, Doc } from "./http.js";
import { LiveEvents } from "./live.js";

export type ControlAction = "pause" | "resume" | "stop";
export type ConversationMode = "user_directed" | "consult";
const ORCHESTRATOR = "/api/roles/ha-management-orchestrator";

export interface SearchOptions {
  q?: string;
  conversationId?: string;
  since?: number;
  until?: number;
  limit?: number;
  before?: string;
}

/**
 * Calls the owner API as the owner. A device token is the credential: `OwnerClient.enroll` trades the pairing
 * code for one, once.
 */
export class OwnerClient {
  readonly #http: Transport;

  constructor(baseUrl: string, token: string, options: ClientOptions = {}) {
    this.#http = new Transport(baseUrl, token, options);
  }

  toJSON(): Doc {
    return { baseUrl: this.#http.baseUrl };
  }

  [Symbol.for("nodejs.util.inspect.custom")](): string {
    return `OwnerClient { baseUrl: '${this.#http.baseUrl}' }`;
  }

  get baseUrl(): string {
    return this.#http.baseUrl;
  }

  /** The device token. Keep it to come back as this device; never log it. */
  get token(): string {
    return this.#http.token ?? "";
  }

  /** Pair with the add-on's pairing code and keep the device token. Five wrong codes lock the address out for a minute. */
  static async enroll(baseUrl: string, pairingCode: string, options: ClientOptions & { deviceName?: string } = {}): Promise<OwnerClient> {
    const http = new Transport(baseUrl, undefined, { ...options, retries: 0 });
    const body = { pairing_code: pairingCode, device_name: options.deviceName ?? "sdk" };
    const doc = expectDoc(await http.request("POST", "/api/device/enroll", { body }), "enroll");
    return new OwnerClient(baseUrl, String(doc["token"]), options);
  }

  /** Get a new device token and use it from now on; the old one works for the broker's grace period. */
  async rotateToken(): Promise<string> {
    const doc = expectDoc(await this.#http.request("POST", "/api/device/token/rotate"), "rotate");
    this.#http.token = String(doc["token"]);
    return this.#http.token;
  }

  // Overview

  async status(days = 90): Promise<Doc> {
    return expectDoc(await this.#http.request("GET", "/api/status", { query: { days } }), "status");
  }

  async sessions(options: { idle?: boolean; expired?: boolean; olderThanDays?: number } = {}): Promise<Doc[]> {
    const query = { idle: options.idle || undefined, expired: options.expired || undefined, older_than_days: options.olderThanDays };
    return expectList(await this.#http.request("GET", "/api/sessions", { query }), "sessions");
  }

  async releaseSession(bindingId: string): Promise<Doc> {
    return expectDoc(await this.#http.request("POST", `/api/sessions/${segment(bindingId)}/release`), "release");
  }

  async retireSession(bindingId: string): Promise<Doc> {
    return expectDoc(await this.#http.request("POST", `/api/sessions/${segment(bindingId)}/retire`), "retire");
  }

  async retireIdle(days: number, bindingIds: string[]): Promise<string[]> {
    const body = { days, binding_ids: bindingIds };
    const doc = expectDoc(await this.#http.request("POST", "/api/sessions/retire-idle", { body }), "retire idle");
    return ((doc["retired"] as unknown[] | undefined) ?? []).map(String);
  }

  async orchestrator(): Promise<Doc> {
    return expectDoc(await this.#http.request("GET", ORCHESTRATOR), "orchestrator");
  }

  /** Assign a live Claude or Codex session, or clear the role with null. */
  async assignOrchestrator(bindingId: string | null): Promise<Doc> {
    return expectDoc(await this.#http.request("POST", ORCHESTRATOR, { body: { binding_id: bindingId }, idempotent: true }), "orchestrator");
  }

  // Conversations

  async conversations(): Promise<Doc[]> {
    return expectList(await this.#http.request("GET", "/api/conversations"), "conversations");
  }

  async createGroup(title: string, mode: ConversationMode = "user_directed"): Promise<Doc> {
    return expectDoc(await this.#http.request("POST", "/api/conversations", { body: { title, mode } }), "create group");
  }

  /** The owner's direct conversation with a session, opened if need be. */
  async openDirect(bindingId: string): Promise<Doc> {
    return expectDoc(await this.#http.request("POST", "/api/direct-conversations", { body: { binding_id: bindingId }, idempotent: true }), "open direct");
  }

  /** The conversation with `members`, `collaboration` and `last_event_seq`. */
  async conversation(conversationId: string): Promise<Doc> {
    return expectDoc(await this.#http.request("GET", `/api/conversations/${segment(conversationId)}`), "conversation");
  }

  async addMember(conversationId: string, bindingId: string): Promise<void> {
    await this.#http.request("POST", `/api/conversations/${segment(conversationId)}/members`, { body: { binding_id: bindingId }, idempotent: true });
  }

  async setMode(conversationId: string, mode: ConversationMode): Promise<Doc> {
    const path = `/api/conversations/${segment(conversationId)}/mode`;
    return expectDoc(await this.#http.request("POST", path, { body: { mode }, idempotent: true }), "mode");
  }

  async startCollaboration(conversationId: string, objective: string, options: { maxTurns?: number; minutes?: number } = {}): Promise<Doc> {
    const body = { objective, max_turns: options.maxTurns ?? 6, minutes: options.minutes ?? 10 };
    return expectDoc(await this.#http.request("POST", `/api/conversations/${segment(conversationId)}/collaboration`, { body }), "collaboration");
  }

  async stopCollaboration(conversationId: string): Promise<Doc> {
    return expectDoc(await this.#http.request("DELETE", `/api/conversations/${segment(conversationId)}/collaboration`), "collaboration");
  }

  /** Pause or resume peer delivery, or stop: cancel every message still queued. */
  async control(conversationId: string, action: ControlAction): Promise<Doc> {
    return expectDoc(await this.#http.request("POST", `/api/conversations/${segment(conversationId)}/control`, { body: { action } }), "control");
  }

  async archive(conversationId: string): Promise<Doc> {
    return expectDoc(await this.#http.request("POST", `/api/conversations/${segment(conversationId)}/archive`), "archive");
  }

  async restore(conversationId: string): Promise<Doc> {
    return expectDoc(await this.#http.request("POST", `/api/conversations/${segment(conversationId)}/restore`), "restore");
  }

  // Messages

  /**
   * Post as the owner. A group needs `recipients` (member session ids); a direct conversation takes none.
   * `clientMessageId` is the idempotency key: the same id and text answers with the first post (`created`
   * false), the same id with other text is a `ConflictError`.
   */
  async send(conversationId: string, text: string, options: SendOptions = {}): Promise<SendResult> {
    const path = `/api/conversations/${segment(conversationId)}/messages`;
    return sendResult(await this.#http.request("POST", path, { body: sendBody(text, options), idempotent: true }), "send");
  }

  /** One message with each recipient's delivery: `state`, `read`, `read_at` and `reason`. */
  async message(messageId: string): Promise<Doc> {
    return expectDoc(await this.#http.request("GET", `/api/messages/${segment(messageId)}`), "message");
  }

  /** Search message history; the answer has `results` and `next_before` (pass it as `before`; null ends). */
  async search(options: SearchOptions): Promise<Doc> {
    const body: Doc = {};
    if (options.q !== undefined) body["q"] = options.q;
    if (options.conversationId !== undefined) body["conversation_id"] = options.conversationId;
    if (options.since !== undefined) body["since"] = options.since;
    if (options.until !== undefined) body["until"] = options.until;
    if (options.limit !== undefined) body["limit"] = options.limit;
    if (options.before !== undefined) body["before"] = options.before;
    return expectDoc(await this.#http.request("POST", "/api/messages/search", { body, idempotent: true }), "search");
  }

  /** Events after the cursor `after` (a page is at most 1000). */
  async events(conversationId: string, options: { after?: number; limit?: number } = {}): Promise<Doc[]> {
    const query = { after: options.after ?? 0, limit: options.limit ?? 500 };
    return expectList(await this.#http.request("GET", `/api/conversations/${segment(conversationId)}/events`, { query }), "events");
  }

  /** Every event after the cursor, paging until the log ends. */
  async *iterEvents(conversationId: string, options: { after?: number; page?: number } = {}): AsyncGenerator<Doc> {
    let cursor = options.after ?? 0;
    const page = options.page ?? 500;
    for (;;) {
      const events = await this.events(conversationId, { after: cursor, limit: page });
      yield* events;
      const last = events[events.length - 1];
      if (events.length < page || last === undefined) return;
      cursor = Number(last["seq"]);
    }
  }

  /** Send the owner's message again to another session. */
  async redirect(deliveryId: string, to: string, expectedState: string): Promise<Doc> {
    const body = { to, expected_state: expectedState };
    return expectDoc(await this.#http.request("POST", `/api/deliveries/${segment(deliveryId)}/redirect`, { body }), "redirect");
  }

  // Tasks

  async tasks(options: { open?: boolean } = {}): Promise<Doc[]> {
    return expectList(await this.#http.request("GET", "/api/tasks", { query: { open: options.open ?? true } }), "tasks");
  }

  /** A task with its `events`. */
  async task(taskId: string): Promise<Doc> {
    return expectDoc(await this.#http.request("GET", `/api/tasks/${segment(taskId)}`), "task");
  }

  async cancelTask(taskId: string, reason?: string): Promise<Doc> {
    const options = reason !== undefined ? { body: { reason } } : {};
    return expectDoc(await this.#http.request("POST", `/api/tasks/${segment(taskId)}/cancel`, options), "cancel");
  }

  // What the broker did

  async refusals(): Promise<Doc[]> {
    return expectList(await this.#http.request("GET", "/api/refusals"), "refusals");
  }

  async limits(): Promise<Doc[]> {
    return expectList(await this.#http.request("GET", "/api/limits"), "limits");
  }

  async wakerStarts(): Promise<Doc[]> {
    return expectList(await this.#http.request("GET", "/api/waker/starts"), "waker starts");
  }

  async breaches(options: { includeClosed?: boolean } = {}): Promise<Doc[]> {
    return expectList(await this.#http.request("GET", "/api/runtime/breaches", { query: { all: options.includeClosed ?? false } }), "breaches");
  }

  async closeBreach(breachId: string): Promise<Doc> {
    return expectDoc(await this.#http.request("POST", `/api/runtime/breaches/${segment(breachId)}/close`), "close");
  }

  async devices(): Promise<Doc[]> {
    return expectList(await this.#http.request("GET", "/api/devices"), "devices");
  }

  async setDeviceEnabled(deviceId: string, enabled: boolean): Promise<Doc> {
    const path = `/api/devices/${segment(deviceId)}/${enabled ? "enable" : "disable"}`;
    return expectDoc(await this.#http.request("POST", path, { idempotent: true }), "device");
  }

  // Live events

  /** The event WebSocket: `const live = await owner.live(); live.subscribe(id, cursor); for await (const m of live) ...` */
  live(options: { csrf?: string } = {}): Promise<LiveEvents> {
    return LiveEvents.connect(this.#http.baseUrl, this.#http.token ?? "", options);
  }
}
