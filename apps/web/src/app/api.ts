// The only way the app talks to the gateway: same origin, control routes only.
// The CSRF token lives in this object and nowhere else.

export type FailureKind = "offline" | "unauthenticated" | "denied" | "not_found" | "failed";

/** A request that got no usable answer. It holds no response text, only the gateway's stable codes. */
export class ApiError extends Error {
  constructor(
    readonly kind: FailureKind,
    readonly status = 0,
    /** Such as `unsupported`. */
    readonly code?: string,
    /** The first rejected input, such as `storage` or `cursor`. */
    readonly field?: string,
  ) {
    super(kind);
    this.name = "ApiError";
  }
}

export interface RequestOptions {
  method?: "GET" | "POST" | "PUT" | "DELETE";
  body?: unknown;
  signal?: AbortSignal;
  /** A 401 answers this call only and does not end the signed-in session. */
  anonymous?: boolean;
}

const PREFIX = "/zipthink/v1/";

function failure(status: number): FailureKind {
  if (status === 401) return "unauthenticated";
  if (status === 403) return "denied";
  if (status === 404) return "not_found";
  return "failed";
}

/** A short lowercase identifier, so that nothing else can reach the screen. */
const stable = (value: unknown) =>
  typeof value === "string" && /^[a-z0-9_.-]{1,64}$/.test(value) ? value : undefined;

/** The code and field of `{"error": SafeError}`. */
async function refusal(response: Response): Promise<[string?, string?]> {
  try {
    const { error } = (await response.json()) as {
      error?: { code?: unknown; fields?: { field?: unknown }[] };
    };
    return [stable(error?.code), stable(error?.fields?.[0]?.field)];
  } catch {
    return [];
  }
}

export class ApiClient {
  /** Called once per 401, after everything in flight was cancelled. */
  onUnauthorized: () => void = () => {};
  #csrf: string | null = null;
  #inFlight = new Set<AbortController>();

  setCsrf(token: string): void {
    this.#csrf = token;
  }

  /** Cancels every request and forgets the token. */
  reset(): void {
    this.#csrf = null;
    for (const controller of this.#inFlight) controller.abort();
    this.#inFlight.clear();
  }

  /**
   * `path` starts with `/zipthink/v1/`. A cancelled call rejects with an
   * `AbortError`, even if its answer had already arrived.
   */
  async request<T>(path: string, options: RequestOptions = {}): Promise<T> {
    const url = new URL(path, window.location.origin);
    if (url.origin !== window.location.origin || !url.pathname.startsWith(PREFIX)) {
      throw new Error("not a control route");
    }
    const { method = "GET", body, signal, anonymous } = options;
    const controller = new AbortController();
    const cancel = () => controller.abort();
    if (signal?.aborted) cancel();
    signal?.addEventListener("abort", cancel);
    this.#inFlight.add(controller);
    const headers: Record<string, string> = {};
    if (body !== undefined) headers["content-type"] = "application/json";
    if (method !== "GET" && this.#csrf) headers["x-zipthink-csrf"] = this.#csrf;
    const stopIfCancelled = () => {
      if (controller.signal.aborted) throw new DOMException("cancelled", "AbortError");
    };
    try {
      stopIfCancelled();
      let response: Response;
      let data: unknown;
      try {
        response = await fetch(url.pathname + url.search, {
          method,
          headers,
          body: body === undefined ? undefined : JSON.stringify(body),
          credentials: "same-origin",
          cache: "no-store",
          redirect: "error",
          signal: controller.signal,
        });
        if (!response.ok) data = await refusal(response);
        else data = response.status !== 204 ? await response.json() : undefined;
      } catch {
        stopIfCancelled();
        throw new ApiError("offline");
      }
      stopIfCancelled();
      if (!response.ok) {
        if (response.status === 401 && !anonymous) {
          this.reset();
          this.onUnauthorized();
        }
        const [code, field] = data as [string?, string?];
        throw new ApiError(failure(response.status), response.status, code, field);
      }
      return data as T;
    } finally {
      signal?.removeEventListener("abort", cancel);
      this.#inFlight.delete(controller);
    }
  }
}
