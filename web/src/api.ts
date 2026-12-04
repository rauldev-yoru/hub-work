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
  /** short human title + summary of the branch (manual wins over AI) */
  label?: Label | null;
}

export interface Label {
  title: string | null;
  summary: string | null;
  source: "manual" | "ai" | null;
  head: string | null;
  /** AI label made for an older head (new one pending) */
  stale: boolean;
  error: string | null;
  model: string | null;
  ms: number | null;
  at: number | null;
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
  /** background "Promover a WSL" */
  promote_status?: "running" | "ok" | "fail" | "interrupted" | null;
  promote_step?: string | null;
  promote_started?: number | null;
  promote_finished?: number | null;
  promote_message?: string | null;
}

export interface BaseUpdate {
  project: string;
  side: Side;
  branch: string;
  status: "updated" | "up_to_date" | "needs_passphrase" | "fail";
  old_sha: string | null;
  new_sha: string | null;
  message: string | null;
  at: number;
}

export interface BaseSide {
  side: Side;
  branch: string;
  sha: string | null;
  current: string | null;
  dirty: boolean;
  offline: boolean;
  /** sides with an ssh-agent: identity loaded? (null = no agent on this side) */
  agent_ready: boolean | null;
  contains: Record<string, boolean>;
  last: BaseUpdate | null;
  error: string | null;
}

/** One signing cache in WSL (gpg-agent / ssh-agent). */
export interface LockState {
  /** unknown = cached but the unlock start was not recorded (no timer) */
  state: "unlocked" | "unknown" | "locked";
  expires_at: number | null;
  /** seconds left at `checked_at` (count down client-side from the fetch time) */
  remaining_s: number | null;
  /** false: upper bound (sliding default-cache-ttl < max-cache-ttl) */
  exact: boolean;
  since: number | null;
  source: "hub" | "terminal" | string | null;
}

export interface UnlockStatus {
  offline: boolean;
  error: string | null;
  checked_at: number;
  key: string | null;
  gpg: LockState | null;
  /** "SSH GitHub": the GitHub key's fingerprint is in the agent. null: no ssh-agent configured for WSL */
  ssh: LockState | null;
  ssh_key?: string | null;
  ssh_fingerprint?: string | null;
  /** other identities in the agent (info only) */
  ssh_other_keys: string[];
  default_cache_ttl: number | null;
  max_cache_ttl: number | null;
  rule: string | null;
}

export interface UnlockResult {
  ok: boolean;
  messages: string[];
  status: UnlockStatus;
}

export interface PromoteStarted {
  changeset_id: number;
  status: "running";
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
  server_clone?: "readonly" | "normal";
  max_worktrees: number;
  managed: number;
  offline: Side[];
  worktrees: WorktreeView[];
}

export interface Project {
  name: string;
  max_worktrees: number;
  sides: Side[];
  /** readonly: the server clone can't commit/push (Yape); normal: personal projects */
  server_clone?: "readonly" | "normal";
  active?: boolean;
}

export interface ProjectFocus {
  project: string | null;
  active: { project: string; worktree_id: number; side: Side; branch: string | null; path: string } | null;
}

async function req<T>(method: string, path: string, body?: unknown): Promise<T> {
  const r = await fetch(path, {
    method,
    // X-Hub-Action: marks a human action from this web (CSRF guard for sensitive endpoints)
    headers: { ...(body ? { "content-type": "application/json" } : {}), ...(method !== "GET" ? { "x-hub-action": "1" } : {}) },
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
  setLabel: (p: string, id: number, title: string | null, summary: string | null) =>
    req<Label | null>("PUT", `${WT(p, id)}/label`, { title, summary }),
  regenLabel: (p: string, id: number) => req<null>("POST", `${WT(p, id)}/label/regenerate`),
  projects: () => req<Project[]>("GET", "/api/projects"),
  activeProject: () => req<ProjectFocus>("GET", "/api/active-project"),
  setActiveProject: (project: string) => req<ProjectFocus>("POST", "/api/active-project", { project }),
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
  openPc: (p: string, id: number) => req<Msg>("POST", `${WT(p, id)}/open-pc`),
  update: (p: string, id: number) => req<Msg>("POST", `${WT(p, id)}/update`),
  diff: (id: number) => req<{ diff: string }>("GET", `/api/changesets/${id}/diff`),
  promote: (p: string, id: number, atBase = false) => req<PromoteStarted>("POST", `${WT(p, id)}/promote`, { at_base: atBase }),
  baseStatus: (p: string, bases: string[]) => req<BaseSide[]>("GET", `${P(p)}/base?bases=${bases.join(",")}`),
  /** human-only: the passphrase is sent once (HTTPS over the tailnet) and never stored */
  baseUpdate: (p: string, side: Side, passphrase?: string) =>
    req<BaseUpdate>("POST", `${P(p)}/base/${side}/update`, passphrase ? { passphrase } : {}),
  unlockStatus: () => req<UnlockStatus>("GET", "/api/wsl/unlock"),
  /** human-only "Desbloquear firma": passphrases sent once (HTTPS over the tailnet), never stored */
  unlock: (passphrase: string, ssh: boolean, sshPassphrase?: string) =>
    req<UnlockResult>("POST", "/api/wsl/unlock", { passphrase, ssh, ssh_passphrase: sshPassphrase || null }),
  validate: (p: string, id: number) => req<{ report_id: number; status: "running" | "queued"; queue_position?: number }>("POST", `${WT(p, id)}/validate`),
};
