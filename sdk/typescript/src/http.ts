import { DuplexError, RateLimitedError, ServerError, TransportError, errorFor } from "./errors.js";

/** A broker document: the SDK types the few fields it relies on and passes the rest through. */
export type Doc = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

export interface ClientOptions {
  /** Milliseconds before a call is given up (default 30000). */
  timeoutMs?: number;
  /** Repeats of a call that is safe to repeat: reads, and writes that carry an idempotency key (default 2). */
  retries?: number;
  /** Milliseconds before the first repeat, doubled each time (default 250). */
  backoffMs?: number;
  /** For tests and special runtimes. Defaults to the global fetch. */
  fetch?: typeof fetch;
}

export interface Answer {
  status: number;
  data: unknown;
}

export interface RequestOptions {
  body?: unknown;
  query?: Record<string, string | number | boolean | undefined | null>;
  /** Present this secret instead of the client's own (enrollment and pairing). */
  token?: string;
  /** A repeat is harmless; true for GET by default. */
  idempotent?: boolean;
}

export function newMessageId(): string {
  return crypto.randomUUID().replaceAll("-", "");
}

const SAFE_SEGMENT = /^[A-Za-z0-9._~:@=,+-]{1,500}$/;

/**
 * One path segment: ids, session and service names, task and request keys. A value outside the closed set of
 * URL-safe characters, or `.` and `..`, is refused rather than encoded, so no id can reach another route.
 */
export function segment(value: string): string {
  if (!SAFE_SEGMENT.test(value) || value === "." || value === "..") {
    throw new TypeError("a path segment may hold letters, digits and the characters . _ ~ : @ = , + - only");
  }
  return value;
}

const RETRY_STATUSES = new Set([502, 503, 504]);
const sleep = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));

/** Sends JSON to one broker with one bearer token: the one place a token is held. */
export class Transport {
  readonly baseUrl: string;
  token: string | undefined;
  private readonly timeoutMs: number;
  private readonly retries: number;
  private readonly backoffMs: number;
  private readonly fetchImpl: typeof fetch;

  constructor(baseUrl: string, token: string | undefined, options: ClientOptions = {}) {
    let parsed: URL;
    try {
      parsed = new URL(baseUrl);
    } catch {
      throw new TypeError("baseUrl must be an http or https address such as http://homeassistant.local:8790");
    }
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
      throw new TypeError("baseUrl must be an http or https address such as http://homeassistant.local:8790");
    }
    if (parsed.username || parsed.password) throw new TypeError("baseUrl must not carry credentials");
    this.baseUrl = `${parsed.origin}${parsed.pathname.replace(/\/+$/, "")}`;
    this.token = token;
    this.timeoutMs = options.timeoutMs ?? 30_000;
    this.retries = Math.max(0, options.retries ?? 2);
    this.backoffMs = options.backoffMs ?? 250;
    this.fetchImpl = options.fetch ?? ((input, init) => fetch(input, init));
  }

  async request(method: string, path: string, options: RequestOptions = {}): Promise<Answer> {
    const idempotent = options.idempotent ?? method === "GET";
    const bearer = options.token ?? this.token;
    let url = this.baseUrl + path;
    const pairs = Object.entries(options.query ?? {}).filter(([, v]) => v !== undefined && v !== null);
    if (pairs.length > 0) {
      const search = new URLSearchParams(pairs.map(([k, v]) => [k, v === true ? "1" : v === false ? "0" : String(v)]));
      url += `?${search.toString()}`;
    }
    const headers: Record<string, string> = { accept: "application/json", "user-agent": "duplex-sdk-typescript/0.1" };
    let body: string | undefined;
    if (options.body !== undefined && options.body !== null) {
      body = JSON.stringify(options.body);
      headers["content-type"] = "application/json";
    }
    if (bearer) headers["authorization"] = `Bearer ${bearer}`;
    const secrets = [bearer, this.token].filter((s): s is string => Boolean(s));
    const attempts = 1 + (idempotent ? this.retries : 0);
    for (let attempt = 0; attempt < attempts; attempt++) {
      const last = attempt === attempts - 1;
      try {
        return await this.once(method, url, path, body, headers, secrets);
      } catch (error) {
        if (last) throw error;
        if (error instanceof RateLimitedError) {
          if (error.retryAfter === undefined || error.retryAfter > 5) throw error;
          await sleep(error.retryAfter * 1000);
          continue;
        }
        const retryable =
          error instanceof TransportError || (error instanceof ServerError && RETRY_STATUSES.has(error.status ?? 0));
        if (!retryable) throw error;
      }
      await sleep(this.backoffMs * 2 ** attempt);
    }
    throw new Error("unreachable");
  }

  private async once(
    method: string,
    url: string,
    path: string,
    body: string | undefined,
    headers: Record<string, string>,
    secrets: string[],
  ): Promise<Answer> {
    let response: Response;
    try {
      // A redirect would carry the Authorization header elsewhere; the broker never redirects.
      response = await this.fetchImpl(url, {
        method,
        headers,
        redirect: "manual",
        signal: AbortSignal.timeout(this.timeoutMs),
        ...(body !== undefined ? { body } : {}),
      });
    } catch (error) {
      const name = error instanceof Error ? error.name : "Error";
      throw new TransportError(`could not reach the broker: ${name}`, { method, path });
    }
    let raw: string;
    try {
      raw = await response.text();
    } catch {
      throw new TransportError("the broker's answer could not be read", { method, path, status: response.status });
    }
    let data: unknown = null;
    if (raw) {
      try {
        data = JSON.parse(raw);
      } catch {
        if (response.ok) {
          throw new TransportError(`the broker's answer (${response.status}) was not JSON`, {
            method,
            path,
            status: response.status,
          });
        }
        data = raw;
      }
    }
    if (response.status === 0 || response.status >= 300) {
      throw errorFor(response.status, data, {
        method,
        path,
        secrets,
        retryAfter: response.headers.get("retry-after"),
      });
    }
    return { status: response.status, data };
  }
}

export function expectDoc(answer: Answer, what: string): Doc {
  if (answer.data === null || typeof answer.data !== "object" || Array.isArray(answer.data)) {
    throw new DuplexError(`${what}: the broker's answer was not an object`, { status: answer.status });
  }
  return answer.data as Doc;
}

export function expectList(answer: Answer, what: string): Doc[] {
  if (!Array.isArray(answer.data)) {
    throw new DuplexError(`${what}: the broker's answer was not a list`, { status: answer.status });
  }
  return answer.data as Doc[];
}
