import { useCallback, useEffect, useRef, useState } from "react";
import { HubError } from "../../lib/http";
import { cx, type CxApproval, type CxConfig, type CxEvent, type CxStatus, type CxThread, type CxUsage } from "./api";
import { refreshOverview } from "./overview";
import { isRunning, isWaiting } from "./util";

/**
 * Live data of the Codex module (D15), one per tab:
 * - ONE `EventSource('/api/codex/events')`; `hello` (every (re)connect) → resync
 *   from the REST snapshot (the hub has no Last-Event-ID replay and drops lagging
 *   clients); a `seq` gap also resyncs.
 * - SSE error, or no `hello` within 5 s → polling (3 s while something runs or
 *   waits, 15 s idle) and SSE retried with backoff 2 → 60 s.
 * - Hidden tab: stream closed, polling stopped; visible again → reopen + resync
 *   (Android suspends background tabs anyway).
 * Events are also fanned out to the open thread pane through `onEvent`.
 */

export type LiveMode = "starting" | "sse" | "polling" | "paused";
/** `kind:"resync"` / `"poll"` are local: the pane re-reads its thread. */
export type LiveEvent = CxEvent | { kind: "resync" | "poll"; thread: null; seq: 0; at: number; data: Record<string, never> };

const KINDS = [
  "connection",
  "approval_requested",
  "approval_resolved",
  "status",
  "name",
  "thread",
  "thread_started",
  "tokens",
  "turn_started",
  "turn_completed",
  "diff",
  "item_started",
  "item_completed",
  "agent_delta",
  "command_output",
  "rate_limits",
  "error",
  "warning",
];

export interface CodexLive {
  status: CxStatus | null;
  /** hub itself unreachable (network error) */
  hubDown: boolean;
  approvals: CxApproval[];
  threads: CxThread[];
  nextCursor: string | null;
  config: CxConfig | null;
  usage: CxUsage | null;
  mode: LiveMode;
  resync: () => Promise<void>;
  loadMore: () => Promise<void>;
  onEvent: (f: (e: LiveEvent) => void) => () => void;
  /** optimistic local edits (rolled back by the next resync when wrong) */
  dropApproval: (rid: string) => void;
  patchThread: (id: string, p: Partial<CxThread>) => void;
  dropThread: (id: string) => void;
  retry: () => Promise<void>;
}

export function useCodexLive(): CodexLive {
  const [status, setStatus] = useState<CxStatus | null>(null);
  const [hubDown, setHubDown] = useState(false);
  const [approvals, setApprovals] = useState<CxApproval[]>([]);
  const [threads, setThreads] = useState<CxThread[]>([]);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [config, setConfig] = useState<CxConfig | null>(null);
  const [usage, setUsage] = useState<CxUsage | null>(null);
  const [mode, setMode] = useState<LiveMode>("starting");

  const listeners = useRef(new Set<(e: LiveEvent) => void>());
  const emit = (e: LiveEvent) => listeners.current.forEach((f) => f(e));
  const loaded = useRef(25);
  const usageAt = useRef(0);
  const syncing = useRef<Promise<void> | null>(null);

  const loadThreads = useCallback(async () => {
    const r = await cx.threads(null, Math.min(100, Math.max(25, loaded.current)));
    setThreads(r.threads);
    setNextCursor(r.next_cursor);
  }, []);

  const loadUsage = useCallback(async (force = false) => {
    if (!force && Date.now() - usageAt.current < 60_000) return;
    usageAt.current = Date.now();
    try {
      setUsage(await cx.usage());
    } catch {
      /* quota card keeps its last data */
    }
  }, []);

  const doSync = useCallback(async () => {
    let st: CxStatus;
    try {
      st = await cx.status();
      setHubDown(false);
    } catch (e) {
      // network error (TypeError) = hub unreachable; HubError = hub answered
      setHubDown(!(e instanceof HubError));
      return;
    }
    setStatus(st);
    if (!st.configured) return;
    const jobs: Promise<unknown>[] = [
      cx.approvals().then((a) => setApprovals(a.approvals)),
      config ? Promise.resolve() : cx.config().then(setConfig),
      loadUsage(),
    ];
    if (st.state === "connected") jobs.push(loadThreads());
    await Promise.allSettled(jobs);
    emit({ kind: "resync", thread: null, seq: 0, at: Date.now(), data: {} });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [config, loadThreads, loadUsage]);

  // one resync at a time; a request during one runs once more afterwards
  const again = useRef(false);
  const resync = useCallback(async () => {
    if (syncing.current) {
      again.current = true;
      return syncing.current;
    }
    const run = (async () => {
      do {
        again.current = false;
        await doSync();
      } while (again.current);
    })();
    syncing.current = run;
    try {
      await run;
    } finally {
      syncing.current = null;
    }
  }, [doSync]);
  const resyncRef = useRef(resync);
  resyncRef.current = resync;

  // debounced helpers for bursts of events
  const timers = useRef<Record<string, ReturnType<typeof setTimeout>>>({});
  const later = (key: string, ms: number, f: () => void) => {
    clearTimeout(timers.current[key]);
    timers.current[key] = setTimeout(f, ms);
  };

  const patchThread = useCallback((id: string, p: Partial<CxThread>) => setThreads((ts) => ts.map((t) => (t.id === id ? { ...t, ...p } : t))), []);
  const dropThread = useCallback((id: string) => setThreads((ts) => ts.filter((t) => t.id !== id)), []);
  const approvalsRef = useRef(approvals);
  approvalsRef.current = approvals;
  const dropApproval = useCallback((rid: string) => {
    const a = approvalsRef.current.find((x) => x.rid === rid);
    if (!a) return;
    approvalsRef.current = approvalsRef.current.filter((x) => x.rid !== rid);
    setApprovals((as) => as.filter((x) => x.rid !== rid));
    setThreads((ts) => ts.map((t) => (t.id === a.thread_id ? { ...t, pending_approvals: Math.max(0, t.pending_approvals - 1) } : t)));
  }, []);

  const handle = useCallback(
    (ev: CxEvent) => {
      const tid = ev.thread;
      const d = ev.data as Record<string, unknown>;
      switch (ev.kind) {
        case "connection":
          setStatus((s) => (s ? { ...s, state: d.state as CxStatus["state"], last_error: (d.error as string | null) ?? null, since: ev.at } : s));
          if (d.state === "connected") later("sync", 300, () => resyncRef.current());
          refreshOverview();
          break;
        case "approval_requested":
          later("approvals", 150, () => cx.approvals().then((a) => setApprovals(a.approvals)).catch(() => {}));
          if (tid) setThreads((ts) => ts.map((t) => (t.id === tid ? { ...t, pending_approvals: t.pending_approvals + 1 } : t)));
          refreshOverview();
          break;
        case "approval_resolved":
          dropApproval(String(d.rid));
          refreshOverview();
          break;
        case "status":
          if (tid) patchThread(tid, { status: String(d.status), active_flags: (d.active_flags as string[]) ?? [] });
          break;
        case "name":
          if (tid) patchThread(tid, { name: (d.name as string | null) ?? null });
          break;
        case "turn_started":
          if (tid) patchThread(tid, { status: "active", turn: { id: String(d.turn), status: "inProgress", error: null } });
          refreshOverview();
          break;
        case "turn_completed":
          if (tid) patchThread(tid, { turn: { id: String(d.turn), status: String(d.status), error: (d.error as string | null) ?? null } });
          later("threads", 1200, () => loadThreads().catch(() => {}));
          refreshOverview();
          break;
        case "thread_started":
        case "thread":
          later("threads", 1200, () => loadThreads().catch(() => {}));
          break;
        case "rate_limits":
          later("usage", 500, () => loadUsage(true));
          break;
      }
      emit(ev);
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [dropApproval, patchThread, loadThreads, loadUsage],
  );
  const handleRef = useRef(handle);
  handleRef.current = handle;

  const hot = threads.some((t) => isRunning(t) || isWaiting(t)) || approvals.length > 0;
  const hotRef = useRef(hot);
  hotRef.current = hot;

  // ── transport: SSE with polling fallback ──
  useEffect(() => {
    let es: EventSource | null = null;
    let helloTimer: ReturnType<typeof setTimeout> | undefined;
    let retryTimer: ReturnType<typeof setTimeout> | undefined;
    let pollTimer: ReturnType<typeof setTimeout> | undefined;
    let failures = 0;
    let lastSeq = 0;
    let polling = false;
    let dead = false;

    const stopPoll = () => {
      polling = false;
      clearTimeout(pollTimer);
    };
    const poll = () => {
      clearTimeout(pollTimer);
      pollTimer = setTimeout(
        async () => {
          if (dead || !polling) return;
          if (document.visibilityState === "visible") {
            await resyncRef.current();
            emit({ kind: "poll", thread: null, seq: 0, at: Date.now(), data: {} });
          }
          poll();
        },
        hotRef.current ? 3000 : 15000,
      );
    };
    const startPoll = () => {
      if (polling) return;
      polling = true;
      setMode("polling");
      resyncRef.current();
      poll();
    };
    const close = () => {
      clearTimeout(helloTimer);
      es?.close();
      es = null;
    };
    const fail = () => {
      if (dead) return;
      close();
      startPoll();
      failures += 1;
      clearTimeout(retryTimer);
      retryTimer = setTimeout(open, Math.min(60, 2 ** failures) * 1000);
    };
    function open() {
      if (dead || document.visibilityState !== "visible") return;
      close();
      let hello = false;
      es = new EventSource("/api/codex/events");
      helloTimer = setTimeout(() => !hello && fail(), 5000);
      es.addEventListener("hello", (e) => {
        hello = true;
        clearTimeout(helloTimer);
        failures = 0;
        lastSeq = 0;
        stopPoll();
        setMode("sse");
        try {
          const st = JSON.parse((e as MessageEvent).data) as CxStatus;
          setStatus(st);
        } catch {
          /* resync reads it */
        }
        resyncRef.current();
      });
      for (const k of KINDS)
        es.addEventListener(k, (e) => {
          let ev: CxEvent;
          try {
            ev = JSON.parse((e as MessageEvent).data) as CxEvent;
          } catch {
            return;
          }
          if (lastSeq && ev.seq > lastSeq + 1) later("sync", 300, () => resyncRef.current());
          lastSeq = Math.max(lastSeq, ev.seq);
          handleRef.current(ev);
        });
      es.onerror = fail;
    }
    const onVis = () => {
      if (document.visibilityState === "visible") {
        setMode((m) => (m === "paused" ? "starting" : m));
        resyncRef.current();
        clearTimeout(retryTimer);
        open();
      } else {
        close();
        stopPoll();
        clearTimeout(retryTimer);
        setMode("paused");
      }
    };
    resyncRef.current();
    open();
    document.addEventListener("visibilitychange", onVis);
    const ts = timers.current;
    return () => {
      dead = true;
      close();
      stopPoll();
      clearTimeout(retryTimer);
      document.removeEventListener("visibilitychange", onVis);
      Object.values(ts).forEach(clearTimeout);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const loadMore = useCallback(async () => {
    if (!nextCursor) return;
    const r = await cx.threads(nextCursor, 25);
    setThreads((ts) => [...ts, ...r.threads.filter((n) => !ts.some((t) => t.id === n.id))]);
    setNextCursor(r.next_cursor);
    loaded.current += r.threads.length;
  }, [nextCursor]);

  const retry = useCallback(async () => {
    try {
      setStatus(await cx.connect());
    } catch {
      /* the resync below reports the state (hub down / still offline) */
    }
    await resync();
  }, [resync]);

  const onEvent = useCallback((f: (e: LiveEvent) => void) => {
    listeners.current.add(f);
    return () => {
      listeners.current.delete(f);
    };
  }, []);

  return { status, hubDown, approvals, threads, nextCursor, config, usage, mode, resync, loadMore, onEvent, dropApproval, patchThread, dropThread, retry };
}
