import { Transport, expectDoc, expectList, newMessageId, segment } from "./http.js";
import type { ClientOptions, Doc } from "./http.js";

const TERMINAL = new Set(["answered", "cancelled", "failed", "expired"]);

/**
 * A service request as the broker keeps it. `state` is `queued`, `delivered`, `answered`, `cancelled`, `failed`
 * or `expired`; `answer` is `{message_id, text, sent_at}` once the session replied.
 */
export interface RequestRecord {
  clientMessageId: string;
  state: string;
  answer: Doc | undefined;
  /** True when this call stored the request; false for a repeat of one already stored. */
  created: boolean;
  answered: boolean;
  done: boolean;
  raw: Doc;
}

function record(doc: Doc, created: boolean): RequestRecord {
  const state = String(doc["state"]);
  return {
    clientMessageId: String(doc["client_message_id"]),
    state,
    answer: doc["answer"] ? (doc["answer"] as Doc) : undefined,
    created,
    answered: state === "answered",
    done: TERMINAL.has(state),
    raw: doc,
  };
}

/** A service is named by the broker's `services` option, and its token only works under its own name. */
export class ServiceClient {
  readonly name: string;
  readonly #http: Transport;
  readonly #root: string;

  constructor(baseUrl: string, name: string, token: string, options: ClientOptions = {}) {
    this.name = name;
    this.#http = new Transport(baseUrl, token, options);
    this.#root = `/api/service/${segment(name)}`;
  }

  toJSON(): Doc {
    return { baseUrl: this.#http.baseUrl, name: this.name };
  }

  [Symbol.for("nodejs.util.inspect.custom")](): string {
    return `ServiceClient { baseUrl: '${this.#http.baseUrl}', name: '${this.name}' }`;
  }

  /**
   * Post status data (up to 500 characters) to a session's notices; it wakes nobody. A repeat of the same
   * `clientMessageId` posts nothing and answers with the same ids. The answer carries `created`.
   */
  async notice(bindingId: string, text: string, options: { clientMessageId?: string } = {}): Promise<Doc> {
    const body = { binding_id: bindingId, client_message_id: options.clientMessageId ?? newMessageId(), text };
    const answer = await this.#http.request("POST", `${this.#root}/notices`, { body, idempotent: true });
    return { ...expectDoc(answer, "notice"), created: answer.status === 201 };
  }

  /**
   * Ask a session to act: `to` is its id or its title as typed, `text` up to 500 characters. The same
   * `clientMessageId` and text answers with the first request instead of waking the session again. A name no live
   * session has, or two share, is an `InvalidError` with code `no_recipient`.
   */
  async request(to: string, text: string, options: { clientMessageId?: string } = {}): Promise<RequestRecord> {
    return this.#request({ to }, text, options.clientMessageId);
  }

  /** Send only to this exact binding. A missing ID never resolves to a session by title. */
  async requestBinding(bindingId: string, text: string, options: { clientMessageId?: string } = {}): Promise<RequestRecord> {
    return this.#request({ binding_id: bindingId }, text, options.clientMessageId);
  }

  async #request(address: { to: string } | { binding_id: string }, text: string, clientMessageId?: string): Promise<RequestRecord> {
    const body = { ...address, client_message_id: clientMessageId ?? newMessageId(), text };
    const answer = await this.#http.request("POST", `${this.#root}/requests`, { body, idempotent: true });
    return record(expectDoc(answer, "request"), answer.status === 201);
  }

  async requestStatus(clientMessageId: string): Promise<RequestRecord> {
    const answer = await this.#http.request("GET", `${this.#root}/requests/${segment(clientMessageId)}`);
    return record(expectDoc(answer, "request status"), false);
  }

  /** Read the request until it ends or `timeoutMs` passes; the last record is returned either way. */
  async waitForAnswer(clientMessageId: string, options: { timeoutMs?: number; pollIntervalMs?: number } = {}): Promise<RequestRecord> {
    const deadline = Date.now() + (options.timeoutMs ?? 60_000);
    const interval = options.pollIntervalMs ?? 1000;
    for (;;) {
      const current = await this.requestStatus(clientMessageId);
      const remaining = deadline - Date.now();
      if (current.done || remaining <= 0) return current;
      await new Promise((resolve) => setTimeout(resolve, Math.min(interval, remaining)));
    }
  }

  /** The live sessions: `id`, `title`, `provider`, `active`. */
  async sessions(): Promise<Doc[]> {
    return expectList(await this.#http.request("GET", `${this.#root}/sessions`), "sessions");
  }

  /** The orchestrator role: `state` (`active`, `inactive`, `unassigned`) and `binding_id`. */
  async orchestrator(): Promise<Doc> {
    return expectDoc(await this.#http.request("GET", `${this.#root}/roles/ha-management-orchestrator`), "orchestrator");
  }
}
