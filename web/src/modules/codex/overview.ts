import { useSyncExternalStore } from "react";

/**
 * Shell-wide Codex summary (Home tile, global chip D12, Personal attention dot).
 * Lives in the MAIN chunk, so it only polls the tiny `GET /api/codex/overview`
 * (ids / states / kinds — no names, prompts or paths) while something in the
 * shell subscribes: 5 s while an approval waits, 15 s otherwise, paused while
 * the tab is hidden. The Codex module calls `refreshOverview()` on its live
 * events so the chip follows the SSE stream when the module is open.
 */
export interface Overview {
  configured: boolean;
  state: string;
  threads: { id: string; state: "running" | "waiting"; project: string | null }[];
  approvals: { id: string; thread: string; kind: string; received_at: number }[];
}

let snap: Overview | null = null;
const subs = new Set<() => void>();
let timer: ReturnType<typeof setTimeout> | null = null;
let inflight = false;

const emit = () => subs.forEach((f) => f());

async function load() {
  if (inflight) return;
  inflight = true;
  try {
    const r = await fetch("/api/codex/overview");
    const d = r.ok ? ((await r.json()) as Partial<Overview>) : null;
    const next: Overview | null = d
      ? { configured: d.configured !== false, state: d.state ?? "not_configured", threads: d.threads ?? [], approvals: d.approvals ?? [] }
      : null;
    if (JSON.stringify(next) !== JSON.stringify(snap)) {
      snap = next;
      emit();
    }
  } catch {
    // hub unreachable: keep the last answer (the chip carries no content)
  } finally {
    inflight = false;
  }
}

function schedule() {
  if (timer) clearTimeout(timer);
  if (!subs.size) return;
  const ms = snap?.approvals.length ? 5_000 : 15_000;
  timer = setTimeout(async () => {
    if (document.visibilityState === "visible") await load();
    schedule();
  }, ms);
}

const onVisible = () => {
  if (document.visibilityState === "visible" && subs.size) load().then(schedule);
};

function subscribe(f: () => void) {
  subs.add(f);
  if (subs.size === 1) {
    document.addEventListener("visibilitychange", onVisible);
    load().then(schedule);
  }
  return () => {
    subs.delete(f);
    if (!subs.size) {
      document.removeEventListener("visibilitychange", onVisible);
      if (timer) clearTimeout(timer);
      timer = null;
    }
  };
}

/** Fetch now (the module calls it on approval/turn events). */
export function refreshOverview() {
  if (subs.size) load().then(schedule);
}

export function useOverview(): Overview | null {
  return useSyncExternalStore(subscribe, () => snap);
}

/** Pending approvals right now (0 when not configured / unknown). */
export const pendingCount = (o: Overview | null) => (o && o.configured ? o.approvals.length : 0);

/** External store for the shell's chip bar: true while an approval waits. */
export const codexChipActive = {
  subscribe,
  get: () => pendingCount(snap) > 0,
};
