import { DuplexError, TransportError } from "./errors.js";
import type { Doc } from "./http.js";

/**
 * `WS /api/events`. Each message has a `type`: `ready`, `event` (with `event`), `subscribed` (with
 * `conversation_id` and the `seq` the replay reached), `error`, or `resync_required` (the client was too slow:
 * reconnect and subscribe again from each cursor). Iteration ends when the socket closes.
 *
 * A device token goes in the Authorization header, which Node's global WebSocket accepts as an init option and a
 * browser's does not: from a browser, pass `csrf` from a paired session instead (the cookie goes with the page).
 */
export class LiveEvents implements AsyncIterable<Doc> {
  readonly #socket: WebSocket;
  readonly #queue: Doc[] = [];
  readonly #waiting: ((value: IteratorResult<Doc>) => void)[] = [];
  #closed = false;

  private constructor(socket: WebSocket) {
    this.#socket = socket;
    socket.addEventListener("message", (event: MessageEvent) => {
      let parsed: unknown;
      try {
        parsed = JSON.parse(String(event.data));
      } catch {
        return;
      }
      this.#push(parsed !== null && typeof parsed === "object" ? (parsed as Doc) : { type: "unknown", value: parsed });
    });
    const finish = () => {
      this.#closed = true;
      for (const waiter of this.#waiting.splice(0)) waiter({ value: undefined, done: true });
    };
    socket.addEventListener("close", finish);
    socket.addEventListener("error", finish);
  }

  #push(message: Doc): void {
    const waiter = this.#waiting.shift();
    if (waiter) waiter({ value: message, done: false });
    else this.#queue.push(message);
  }

  toJSON(): Doc {
    return { live: true };
  }

  /** Connect and wait for `ready`. */
  static async connect(baseUrl: string, token: string, options: { csrf?: string; timeoutMs?: number } = {}): Promise<LiveEvents> {
    const url = new URL(baseUrl);
    url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
    url.pathname = `${url.pathname.replace(/\/+$/, "")}/api/events`;
    let socket: WebSocket;
    try {
      // Node's global WebSocket takes `headers` as an init option; the DOM typing does not list it.
      const init = token ? { headers: { authorization: `Bearer ${token}` } } : undefined;
      const Construct = WebSocket as unknown as new (url: string, init?: unknown) => WebSocket;
      socket = new Construct(url.toString(), init);
    } catch {
      throw new TransportError("could not open the live stream");
    }
    await new Promise<void>((resolve, reject) => {
      const timer = setTimeout(() => reject(new TransportError("the live stream did not open in time")), options.timeoutMs ?? 10_000);
      socket.addEventListener("open", () => {
        clearTimeout(timer);
        resolve();
      });
      socket.addEventListener("error", () => {
        clearTimeout(timer);
        reject(new TransportError("could not reach the broker for the live stream"));
      });
    }).catch((error: unknown) => {
      socket.close();
      throw error;
    });
    const live = new LiveEvents(socket);
    if (options.csrf !== undefined) socket.send(JSON.stringify({ type: "hello", csrf: options.csrf }));
    const first = await live.next();
    if (first?.["type"] !== "ready") {
      live.close();
      throw new DuplexError(`the live stream did not start: ${String(first?.["detail"] ?? first?.["type"] ?? "closed")}`);
    }
    return live;
  }

  /** Replay the conversation's events after `after`, then keep streaming; `subscribed` ends the replay. */
  subscribe(conversationId: string, after = 0): void {
    this.#socket.send(JSON.stringify({ type: "subscribe", conversation_id: conversationId, after }));
  }

  /** The next message, or undefined once the socket has closed. */
  next(): Promise<Doc | undefined> {
    const queued = this.#queue.shift();
    if (queued) return Promise.resolve(queued);
    if (this.#closed) return Promise.resolve(undefined);
    return new Promise((resolve) => this.#waiting.push((result) => resolve(result.done ? undefined : result.value)));
  }

  close(): void {
    this.#socket.close();
  }

  [Symbol.asyncIterator](): AsyncIterator<Doc> {
    return {
      next: async () => {
        const message = await this.next();
        return message === undefined ? { value: undefined, done: true } : { value: message, done: false };
      },
    };
  }
}
