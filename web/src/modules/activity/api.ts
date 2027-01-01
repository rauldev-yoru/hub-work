import type { Side } from "../work/public";

export interface ActivityItem {
  key: string;
  kind: "validate" | "promote" | "tsc" | "lint" | "test" | "build" | "install" | string;
  source: "hub" | "hook" | "scan";
  who: string | null;
  command: string;
  worktree_id: number;
  project: string | null;
  branch: string | null;
  side: Side | null;
  status: "queued" | "running" | "done" | "lost" | "ok" | "fail" | "interrupted";
  started_at: number;
  finished_at: number | null;
  elapsed_ms: number;
  /** wall time of a finished run */
  duration_ms: number | null;
  expected_ms: number | null;
  progress: number | null;
  exit_code: number | null;
  tail: string | null;
  live_log: boolean;
  queue_position: number | null;
  report_id: number | null;
  current: string | null;
  checks_done: number | null;
  checks_total: number | null;
  contained: boolean;
  background: boolean;
}

export interface SliceUsage {
  side: Side | null;
  slice: string;
  memory_current: number | null;
  memory_max: number | null;
  memory_high: number | null;
  tasks: number | null;
  cpu_percent: number | null;
}

export interface ActivitySnapshot {
  running: ActivityItem[];
  queued: ActivityItem[];
  recent: ActivityItem[];
  heavy_running: number;
  max_heavy_jobs: number;
  offline: Side[];
  slices: SliceUsage[];
  scanned_at: number | null;
}

export const activityApi = {
  get: async (): Promise<ActivitySnapshot> => {
    const r = await fetch("/api/activity");
    const d = await r.json().catch(() => null);
    if (!r.ok) throw new Error(d?.error ?? `HTTP ${r.status}`);
    return d;
  },
  reportLog: async (id: number, lines = 400): Promise<string> => {
    const r = await fetch(`/api/activity/reports/${id}/log?lines=${lines}`);
    const d = await r.json().catch(() => null);
    if (!r.ok) throw new Error(d?.error ?? `HTTP ${r.status}`);
    return d.log as string;
  },
};
