export type Side = "server" | "wsl";
export type Health = "clean" | "dirty" | "missing" | "offline";

export interface WorktreeView {
  id: number;
  project: string;
  side: Side;
  branch: string | null;
  path: string;
  origin: "raul" | "agent" | "cron" | "adopted";
  port: number | null;
  managed: boolean;
  health: Health;
  head: string | null;
  unpushed: number | null;
  active: boolean;
  dev_running: boolean;
  app_url: string | null;
  editor_url: string | null;
  can_dev: boolean;
  can_update: boolean;
  can_validate: boolean;
  report: Report | null;
  changeset?: ChangeSet | null;
}

export interface ChangeSet {
  id: number;
  worktree_id: number;
  branch: string | null;
  base: string;
  files: string[];
  insertions: number;
  deletions: number;
  bytes: number;
  created_at: number;
  promoted_at: number | null;
  promoted_to: number | null;
}

export interface Promoted {
  worktree: { id: number; path: string; branch: string | null };
  changeset: ChangeSet;
  started_from: string;
  warnings: string[];
}

export interface CheckResult {
  name: string;
  cmd: string;
  code: number;
  ok: boolean;
  duration_ms: number;
  tail: string;
}

export interface Report {
  id: number;
  worktree_id: number;
  status: "queued" | "running" | "ok" | "fail" | "interrupted";
  current?: string | null;
  queue_position?: number | null;
  head: string | null;
  started_at: number;
  finished_at: number | null;
  checks: CheckResult[];
}

export interface Listing {
  project: string;
  max_worktrees: number;
  managed: number;
  offline: Side[];
  worktrees: WorktreeView[];
}

export interface Project {
  name: string;
  max_worktrees: number;
  sides: Side[];
}

async function req<T>(method: string, path: string, body?: unknown): Promise<T> {
  const r = await fetch(path, {
    method,
    headers: body ? { "content-type": "application/json" } : undefined,
    body: body ? JSON.stringify(body) : undefined,
  });
  const data = await r.json().catch(() => null);
  if (!r.ok) throw new Error(data?.error ?? `HTTP ${r.status}`);
  return data as T;
}

const P = (p: string) => `/api/projects/${encodeURIComponent(p)}`;
const WT = (p: string, id: number) => `${P(p)}/worktrees/${id}`;
type Msg = { message: string };

export const api = {
  projects: () => req<Project[]>("GET", "/api/projects"),
  list: (p: string) => req<Listing>("GET", `${P(p)}/worktrees`),
  sync: (p: string) => req<{ adopted: string[] }>("POST", `${P(p)}/sync`),
  create: (p: string, branch: string, side: Side) =>
    req<{ warnings: string[] }>("POST", `${P(p)}/worktrees`, { branch, side, origin: "raul" }),
  use: (p: string, id: number) => req("POST", `${P(p)}/use`, { sel: String(id) }),
  adopt: (p: string, id: number) => req("POST", `${P(p)}/adopt`, { sel: String(id) }),
  rm: (p: string, id: number, force: boolean) => req<Msg>("DELETE", `${WT(p, id)}${force ? "?force=true" : ""}`),
  devStart: (p: string, id: number) => req<Msg>("POST", `${WT(p, id)}/dev/start`),
  devStop: (p: string, id: number) => req<Msg>("POST", `${WT(p, id)}/dev/stop`),
  devLog: (p: string, id: number) => req<{ log: string }>("GET", `${WT(p, id)}/dev/log?lines=300`),
  update: (p: string, id: number) => req<Msg>("POST", `${WT(p, id)}/update`),
  diff: (id: number) => req<{ diff: string }>("GET", `/api/changesets/${id}/diff`),
  promote: (p: string, id: number, atBase = false) => req<Promoted>("POST", `${WT(p, id)}/promote`, { at_base: atBase }),
  validate: (p: string, id: number) => req<{ report_id: number; status: "running" | "queued"; queue_position?: number }>("POST", `${WT(p, id)}/validate`),
};
