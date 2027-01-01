import { req as http } from "../../lib/http";
import type { Side } from "../work/public";

/** Target of every call: a worktree (sel), else an explicit dir on a side, else the hub's active worktree. */
export interface OcTarget {
  side: Side;
  dir: string | null;
  worktree_id: number | null;
  branch: string | null;
}
export interface OcStatus {
  target: OcTarget;
  url: string;
  up: boolean;
  version?: string;
  error?: string;
  can_start: boolean;
}
export interface OcSession {
  id: string;
  title: string | null;
  directory: string | null;
  status: "busy" | "idle";
  outcome: string | null;
  model: string | null;
  created: number | null;
  updated: number | null;
  pending: number;
}
export interface OcPerm {
  id: string;
  session: string;
  action: string;
  resources: string[];
  save: string[];
}
export interface OcMsg {
  id: string;
  role: "user" | "assistant" | "idle" | string;
  at: number | null;
  text: string;
  tools: string[];
  agent: string | null;
  outcome: string | null;
}
export interface OcFile {
  file: string;
  status: string | null;
  additions: number;
  deletions: number;
  patch: string | null;
}
export type Decision = "once" | "always" | "reject";
export type Sel = { sel?: string; side?: Side; dir?: string; project?: string };

const qs = (t: Sel, extra: Record<string, string | number> = {}) => {
  const p = new URLSearchParams();
  Object.entries({ ...t, ...extra }).forEach(([k, v]) => v != null && v !== "" && p.set(k, String(v)));
  const s = p.toString();
  return s ? `?${s}` : "";
};

const req = <T>(method: string, path: string, body?: unknown) => http<T>(method, `/api/opencode${path}`, body);

const S = (id: string) => `/sessions/${encodeURIComponent(id)}`;
export const oc = {
  status: (t: Sel) => req<OcStatus>("GET", `/status${qs(t)}`),
  ensure: (t: Sel) => req<{ started: boolean }>("POST", `/ensure${qs(t)}`),
  sessions: (t: Sel) => req<{ target: OcTarget; sessions: OcSession[]; permissions: OcPerm[] }>("GET", `/sessions${qs(t)}`),
  create: (t: Sel, prompt: string) => req<{ session: OcSession }>("POST", `/sessions${qs(t)}`, { prompt }),
  session: (t: Sel, id: string) => req<{ session: OcSession; messages: OcMsg[] }>("GET", `${S(id)}${qs(t, { n: 30 })}`),
  prompt: (t: Sel, id: string, text: string) => req("POST", `${S(id)}/prompt${qs(t)}`, { text }),
  interrupt: (t: Sel, id: string) => req("POST", `${S(id)}/interrupt${qs(t)}`, {}),
  diff: (t: Sel, id: string) => req<OcFile[]>("GET", `${S(id)}/diff${qs(t)}`),
  vcs: (t: Sel) => req<{ files: OcFile[] }>("GET", `/vcs${qs(t)}`),
  reply: (t: Sel, rid: string, session: string, decision: Decision) =>
    req("POST", `/permissions/${encodeURIComponent(rid)}/reply${qs(t)}`, { decision, session }),
  openPc: (t: Sel, id: string) => req<{ message: string }>("POST", `${S(id)}/open-pc${qs(t)}`),
};
