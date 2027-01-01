/** Error of a hub API call: `message` is the backend's final (Spanish) text, `code` its machine code. */
export class HubError extends Error {
  readonly status: number;
  readonly code: string | null;
  constructor(message: string, status: number, code: string | null) {
    super(message);
    this.name = "HubError";
    this.status = status;
    this.code = code;
  }
}

/**
 * Platform JSON request to the hub. Every non-GET carries `X-Hub-Action: 1`
 * (marks a human action from this web: CSRF guard for sensitive endpoints);
 * `{error, code}` bodies → `HubError` with the backend text verbatim.
 */
export async function req<T>(method: string, path: string, body?: unknown): Promise<T> {
  const r = await fetch(path, {
    method,
    headers: { ...(body ? { "content-type": "application/json" } : {}), ...(method !== "GET" ? { "x-hub-action": "1" } : {}) },
    body: body ? JSON.stringify(body) : undefined,
  });
  const data = await r.json().catch(() => null);
  if (!r.ok) throw new HubError(data?.error ?? `HTTP ${r.status}`, r.status, typeof data?.code === "string" ? data.code : null);
  return data as T;
}
