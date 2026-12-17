/** Typed errors. The broker answers an error as `{"error": "<code>", "detail": "<text>"}`; each status has a class. */

const REDACTED = "[redacted]";

export interface ErrorContext {
  status?: number;
  code?: string;
  method?: string;
  path?: string;
}

/** Any failure of a call. `status` is undefined when the broker was not reached. The text never holds a token. */
export class DuplexError extends Error {
  readonly status: number | undefined;
  readonly code: string;
  readonly detail: string;
  readonly method: string;
  readonly path: string;

  constructor(detail: string, context: ErrorContext = {}) {
    const code = context.code ?? "error";
    const method = context.method ?? "";
    const where = method ? ` (${method} ${context.path ?? ""})` : "";
    const label = context.status !== undefined ? `${context.status} ${code}` : code;
    super(`${label}: ${detail}${where}`);
    this.name = new.target.name;
    this.status = context.status;
    this.code = code;
    this.detail = detail;
    this.method = method;
    this.path = context.path ?? "";
  }
}

/** 400: the broker could not read the request. */
export class BadRequestError extends DuplexError {}
/** 401: no token, or one the route does not take (an enrollment, service, device or adapter token). */
export class UnauthenticatedError extends DuplexError {}
/** 403: a wrong or superseded token, a wrong pairing code, or an action the caller may not take. */
export class ForbiddenError extends DuplexError {}
/** 404: no such conversation, message, task, sender or service request. */
export class NotFoundError extends DuplexError {}
/** 409: a repeated `client_message_id` with other content, a stopped conversation, or an ended task. */
export class ConflictError extends DuplexError {}
/** 410. */
export class GoneError extends DuplexError {}
/** 422: read and refused (`invalid`, `mode_unsupported`, `tasks_unsupported`, `no_recipient`). */
export class InvalidError extends DuplexError {}
/** 429: `retryAfter` is the seconds the broker asks the caller to wait, when it says. */
export class RateLimitedError extends DuplexError {
  retryAfter: number | undefined;
}
/** 5xx: the broker failed. */
export class ServerError extends DuplexError {}
/** The broker was not reached or its answer was not read: connection refused, timeout, bad JSON. */
export class TransportError extends DuplexError {}

const BY_STATUS: Record<number, new (detail: string, context?: ErrorContext) => DuplexError> = {
  400: BadRequestError,
  401: UnauthenticatedError,
  403: ForbiddenError,
  404: NotFoundError,
  409: ConflictError,
  410: GoneError,
  422: InvalidError,
  429: RateLimitedError,
};
const CODE_BY_STATUS: Record<number, string> = {
  400: "bad_request",
  401: "unauthenticated",
  403: "forbidden",
  404: "not_found",
  409: "conflict",
  410: "gone",
  422: "invalid",
  429: "too_many_requests",
};

function detailText(body: unknown, status: number): { code: string; detail: string } {
  let code = CODE_BY_STATUS[status] ?? "error";
  if (body !== null && typeof body === "object") {
    const record = body as Record<string, unknown>;
    if (typeof record["error"] === "string" && record["error"]) code = record["error"];
    const detail = record["detail"];
    if (Array.isArray(detail)) {
      // FastAPI's validation list: [{loc, msg}].
      const parts = detail.map((item) => {
        if (item !== null && typeof item === "object") {
          const entry = item as { loc?: unknown[]; msg?: unknown };
          const where = (entry.loc ?? []).filter((p) => p !== "body").join(".");
          return `${where}: ${String(entry.msg ?? "")}`.replace(/^: /, "").trim();
        }
        return String(item);
      });
      return { code, detail: parts.join("; ") || "invalid request" };
    }
    if (detail !== undefined && detail !== null) return { code, detail: String(detail) };
  }
  if (typeof body === "string" && body.trim()) return { code, detail: body.trim().slice(0, 300) };
  return { code, detail: `HTTP ${status}` };
}

/** The error for a failed answer, with every token in `secrets` cut out of its text. */
export function errorFor(
  status: number,
  body: unknown,
  context: { method: string; path: string; secrets?: readonly string[]; retryAfter?: string | null },
): DuplexError {
  const parsed = detailText(body, status);
  let detail = parsed.detail;
  for (const secret of context.secrets ?? []) {
    if (secret) detail = detail.split(secret).join(REDACTED);
  }
  const Class = BY_STATUS[status] ?? (status >= 500 ? ServerError : DuplexError);
  const error = new Class(detail, { status, code: parsed.code, method: context.method, path: context.path });
  if (error instanceof RateLimitedError && context.retryAfter) {
    const seconds = Number(context.retryAfter);
    if (Number.isFinite(seconds)) error.retryAfter = seconds;
  }
  return error;
}
