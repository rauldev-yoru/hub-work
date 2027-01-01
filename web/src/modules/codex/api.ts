import { HubError, req as http } from "../../lib/http";

/**
 * Client of the hub's `/api/codex/*` (crates/hub-server/src/codex.rs). Every
 * call from this web is a HUMAN action: `req()` sends `X-Hub-Action: 1` on
 * every non-GET (accept / acceptForSession / focus require it).
 */

export type ConnState = "not_configured" | "pc_offline" | "connecting" | "connected" | "bridge_down";

export interface CxStatus {
  configured: boolean;
  state: ConnState;
  since?: number | null;
  last_error?: string | null;
  connected_at?: number | null;
  pending_approvals?: number;
  active_threads?: number;
  attempts?: number;
}

export interface CxTurn {
  id: string;
  /** inProgress | completed | interrupted | failed */
  status: string;
  error: string | null;
}

export interface CxThread {
  id: string;
  name: string | null;
  preview: string | null;
  cwd: string | null;
  /** alias of the configured project containing `cwd` (null outside every project) */
  project: string | null;
  model: string | null;
  effort: string | null;
  /** client that started it: "hub_work" = this hub ("Del hub") */
  originator: string | null;
  /** unix SECONDS */
  created_at: number | null;
  updated_at: number | null;
  /** idle | active | notLoaded | systemError | unknown */
  status: string;
  active_flags: string[];
  turn: CxTurn | null;
  pending_approvals: number;
}

export interface CxFileChange {
  path: string;
  kind: string | null;
  additions: number;
  deletions: number;
  redacted: boolean;
}

export interface CxApproval {
  rid: string;
  method: string;
  /** command | file_change | permissions | elicitation | user_input | other */
  kind: string;
  thread_id: string;
  turn_id: string | null;
  item_id: string | null;
  command: string | null;
  cwd: string | null;
  reason: string | null;
  grant_root: string | null;
  files: string[];
  file_changes: CxFileChange[];
  available_decisions: string[];
  /** ms */
  received_at: number;
}

export interface CxApprovalFile extends CxFileChange {
  patch: string;
}

export type Decision = "accept" | "acceptForSession" | "decline" | "cancel";

export interface CxPreset {
  id: string;
  label: string;
  model: string | null;
  effort: string | null;
}

export interface CxConfig {
  configured: boolean;
  projects: { alias: string; path: string }[];
  defaults: { model: string | null; effort: string | null; sandbox: string };
  sandboxes: string[];
  presets: CxPreset[];
}

export interface RateWindow {
  usedPercent: number;
  /** unix seconds */
  resetsAt: number | null;
  windowDurationMins: number | null;
}

export interface CxUsage {
  state: ConnState;
  rate_limits: {
    planType?: string | null;
    primary?: RateWindow | null;
    secondary?: RateWindow | null;
    rateLimitReachedType?: string | null;
  } | null;
  raw?: { ordinaryUsageAllowed?: boolean } | null;
  fetched_at: number | null;
  stale: boolean;
  error: string | null;
}

/** Normalized history item (`GET messages`, newest first on the wire). */
export type CxMsg =
  | { type: "user"; id: string | null; text: string }
  | { type: "agent"; id: string | null; text: string }
  | { type: "reasoning"; id: string | null; summary: string }
  | { type: "plan"; id: string | null; text: string }
  | {
      type: "command";
      id: string | null;
      command: string | null;
      cwd: string | null;
      status: string | null;
      exit_code: number | null;
      duration_ms: number | null;
      output: string | null;
    }
  | { type: "file_change"; id: string | null; status: string | null; files: { path: string | null; kind: string | null }[] }
  | { type: "mcp_tool"; id: string | null; server: string | null; tool: string | null; status: string | null; error: string | null }
  | { type: "tool"; id: string | null; tool: string | null; status: string | null }
  | { type: "turn"; id: string; status: string; error: string | null; started_at: number | null; completed_at: number | null }
  | { type: string; id: string | null };

export interface CxDiffFile {
  path: string;
  additions: number;
  deletions: number;
  redacted: boolean;
  patch: string | null;
}

export interface CxDiff {
  source: "live" | "history" | "none";
  turn_id: string | null;
  files: CxDiffFile[];
}

export interface CxEvent {
  seq: number;
  at: number;
  thread: string | null;
  kind: string;
  data: Record<string, unknown>;
}

export interface CxDetail {
  thread: CxThread;
  live: { turn: CxTurn | null; status: string; active_flags: string[]; last_agent_message: string } | null;
  approvals: CxApproval[];
  /** newest first */
  events: CxEvent[];
}

const req = <T>(method: string, path: string, body?: unknown) => http<T>(method, `/api/codex${path}`, body);
const T = (id: string) => `/threads/${encodeURIComponent(id)}`;

/** `{configured:false}` answers come back as 200: normalize to a `not_configured` error. */
async function cfgd<T extends object>(p: Promise<T>): Promise<T> {
  const v = await p;
  if ((v as { configured?: boolean }).configured === false) throw new HubError("Codex no está configurado en este hub", 200, "not_configured");
  return v;
}

export const cx = {
  status: () => req<CxStatus>("GET", "/status"),
  connect: () => req<CxStatus>("POST", "/connect"),
  config: () => cfgd(req<CxConfig>("GET", "/config")),
  threads: (cursor?: string | null, limit = 25) =>
    cfgd(req<{ threads: CxThread[]; next_cursor: string | null }>("GET", `/threads?limit=${limit}${cursor ? `&cursor=${encodeURIComponent(cursor)}` : ""}`)),
  create: (b: { project: string; prompt: string; name?: string; model?: string; effort?: string; sandbox?: string }) =>
    req<{ thread_id: string; name: string; turn_id: string }>("POST", "/threads", { ...b, wait: false }),
  thread: (id: string) => cfgd(req<CxDetail>("GET", `${T(id)}?events=40`)),
  messages: (id: string, n: number) => cfgd(req<{ messages: CxMsg[] }>("GET", `${T(id)}/messages?n=${n}&max=8000`)),
  /** `steer:true` always: the hub starts a turn when none runs, steers the running one otherwise */
  prompt: (id: string, text: string) => req<{ mode: "start" | "steer"; turn_id: string }>("POST", `${T(id)}/prompt`, { text, steer: true }),
  interrupt: (id: string) => req<{ interrupted: boolean }>("POST", `${T(id)}/interrupt`, {}),
  diff: (id: string) => cfgd(req<CxDiff>("GET", `${T(id)}/diff?max=40000`)),
  rename: (id: string, name: string) => req("POST", `${T(id)}/name`, { name }),
  archive: (id: string) => req("POST", `${T(id)}/archive`, {}),
  focus: (id: string) => req("POST", `${T(id)}/focus`, {}),
  approvals: () => cfgd(req<{ state: ConnState; approvals: CxApproval[] }>("GET", "/approvals")),
  approval: (rid: string) => req<{ approval: CxApproval; files: CxApprovalFile[] }>("GET", `/approvals/${encodeURIComponent(rid)}?max=40000`),
  reply: (rid: string, decision: Decision) => req("POST", `/approvals/${encodeURIComponent(rid)}/reply`, { decision }),
  usage: () => cfgd(req<CxUsage>("GET", "/usage")),
};

/** `clientInfo.name` of this hub's Codex connection (thread `originator`). */
export const HUB_ORIGINATOR = "hub_work";
