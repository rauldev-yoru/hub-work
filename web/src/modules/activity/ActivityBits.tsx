import { useEffect, useState } from "react";
import { ChevronDown, ChevronRight, Laptop, Loader2, Server, ShieldCheck } from "lucide-react";
import { cn } from "../../lib/cn";
import { Badge, type Tone } from "../../ui/badge";
import { activityApi, type ActivityItem, type SliceUsage } from "./api";

export const KIND: Record<string, string> = { validate: "Validación", promote: "Promover a WSL", tsc: "tsc", lint: "lint", test: "tests", build: "build", install: "npm install" };
const SOURCE: Record<string, string> = { hub: "hub", hook: "agente", scan: "proceso" };
const STATUS: Record<string, { tone: Tone; label: string }> = {
  queued: { tone: "warn", label: "en cola" },
  running: { tone: "info", label: "corriendo" },
  done: { tone: "neutral", label: "terminó" },
  ok: { tone: "ok", label: "ok" },
  fail: { tone: "bad", label: "falló" },
  lost: { tone: "neutral", label: "sin final" },
  interrupted: { tone: "neutral", label: "interrumpida" },
};

export const dur = (ms: number) => {
  if (ms < 10_000) return `${(ms / 1000).toFixed(1)}s`;
  const s = Math.round(ms / 1000);
  return s < 60 ? `${s}s` : `${Math.floor(s / 60)}m ${String(s % 60).padStart(2, "0")}s`;
};
export const gb = (b: number | null) => (b == null ? "∞" : `${(b / 2 ** 30).toFixed(1)} GB`);

/** ETA bar: determinate when there is history, indeterminate stripe otherwise. */
export function Progress({ value, className }: { value: number | null; className?: string }) {
  return (
    <div className={cn("relative h-1.5 overflow-hidden rounded-full bg-surface-3", className)}>
      {value == null ? (
        <div className="absolute inset-y-0 w-1/3 animate-[hwslide_1.4s_ease-in-out_infinite] rounded-full bg-accent/70" />
      ) : (
        <div className="h-full rounded-full bg-accent transition-[width] duration-700" style={{ width: `${Math.max(3, value * 100)}%` }} />
      )}
    </div>
  );
}

/** Client-side ticking elapsed so the line moves between polls. */
function useElapsed(it: ActivityItem) {
  const [now, setNow] = useState(() => Date.now());
  const live = it.status === "running";
  useEffect(() => {
    if (!live) return;
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(t);
  }, [live]);
  return live ? Math.max(it.elapsed_ms, now - it.started_at * 1000) : it.elapsed_ms;
}

export function ActivityRow({ it, compact }: { it: ActivityItem; compact?: boolean }) {
  const [open, setOpen] = useState(false);
  const elapsed = useElapsed(it);
  const st = STATUS[it.status] ?? STATUS.done;
  const running = it.status === "running";
  const progress = running && it.expected_ms ? Math.min(0.99, elapsed / it.expected_ms) : it.progress;
  const eta = running && it.expected_ms ? Math.max(0, it.expected_ms - elapsed) : null;
  const failed = it.status === "fail" || (it.exit_code != null && it.exit_code !== 0);
  const SideI = it.side === "wsl" ? Laptop : Server;
  const name = it.branch ? it.branch.split("/").slice(-1)[0] : `#${it.worktree_id}`;
  return (
    <div className="rounded-xl border border-line bg-surface">
      <button className="flex min-h-14 w-full flex-col gap-1.5 px-3 py-2.5 text-left" onClick={() => setOpen(!open)} aria-expanded={open}>
        <div className="flex w-full items-center gap-2 text-sm">
          {open ? <ChevronDown className="size-4 shrink-0 text-muted" /> : <ChevronRight className="size-4 shrink-0 text-muted" />}
          {running ? <Loader2 className="size-4 shrink-0 animate-spin text-info" /> : null}
          <b className="shrink-0">{KIND[it.kind] ?? it.kind}</b>
          {it.current && <span className="shrink-0 font-mono text-xs text-accent-soft">{it.current} {it.checks_done != null && it.checks_total ? `${it.checks_done + 1}/${it.checks_total}` : ""}</span>}
          <span className="min-w-0 truncate font-mono text-xs text-muted" title={it.branch ?? ""}>
            <SideI className="mr-1 inline size-3.5" />
            {name} <span className="opacity-60">#{it.worktree_id}</span>
          </span>
          <span className="flex-1" />
          <span className="shrink-0 text-xs tabular-nums text-muted">
            {it.status === "queued" ? `#${it.queue_position} en cola` : running ? `${dur(elapsed)}${eta != null ? ` · ~${dur(eta)}` : ""}` : dur(it.duration_ms ?? elapsed)}
          </span>
        </div>
        {running && <Progress value={progress} />}
        {!compact && (
          <div className="flex flex-wrap items-center gap-1.5">
            <Badge tone={failed ? "bad" : st.tone} dot={running}>{failed && it.status === "done" ? `exit ${it.exit_code}` : st.label}</Badge>
            <Badge>{SOURCE[it.source] ?? it.source}{it.who ? ` · ${it.who}` : ""}</Badge>
            {it.contained && <Badge tone="accent"><ShieldCheck className="size-3" /> contenido</Badge>}
            {it.status === "done" && it.exit_code === 0 && <Badge tone="ok">exit 0</Badge>}
          </div>
        )}
      </button>
      {open && <Detail it={it} />}
    </div>
  );
}

// eslint-disable-next-line no-control-regex
const stripAnsi = (s: string) => s.replace(/\x1b\[[0-9;?]*[A-Za-z]/g, "");

function Detail({ it }: { it: ActivityItem }) {
  const [log, setLog] = useState<string | null>(null);
  const live = it.live_log && it.report_id != null && it.status === "running";
  useEffect(() => {
    if (!live) return;
    let alive = true;
    const f = () => activityApi.reportLog(it.report_id!).then((l) => alive && setLog(l)).catch(() => {});
    f();
    const t = setInterval(f, 2000);
    return () => { alive = false; clearInterval(t); };
  }, [live, it.report_id]);
  const text = live ? log : it.tail;
  return (
    <div className="grid gap-2 border-t border-line px-3 py-2 text-xs">
      <div className="font-mono break-all text-muted">{it.command || "—"}</div>
      {it.expected_ms == null && it.status === "running" && <div className="text-muted">Sin historial para estimar: progreso indeterminado.</div>}
      {text ? (
        <pre className="max-h-80 overflow-auto rounded-lg border border-line bg-bg p-3 font-mono text-[11px] leading-relaxed whitespace-pre-wrap text-muted">{stripAnsi(text)}</pre>
      ) : (
        <div className="text-muted">
          {it.status === "queued"
            ? "Esperando un hueco: se alcanzó el límite de trabajos pesados. Arranca sola cuando termine otro."
            : it.status === "running"
            ? live ? "Cargando salida en vivo…" : "Salida en vivo no disponible para este proceso: se muestra el final cuando termine."
            : "Sin salida registrada."}
        </div>
      )}
    </div>
  );
}

export function SliceMeter({ s }: { s: SliceUsage }) {
  const max = s.memory_max ?? null;
  const pct = max && s.memory_current != null ? s.memory_current / max : null;
  return (
    <div className="rounded-xl border border-line bg-surface px-3 py-2.5 text-xs">
      <div className="mb-1.5 flex items-center gap-2">
        {s.side === "wsl" ? <Laptop className="size-4 text-muted" /> : <Server className="size-4 text-muted" />}
        <b className="text-sm">{s.side === "wsl" ? "WSL" : "Server"}</b>
        <span className="font-mono text-muted">{s.slice}</span>
        <span className="flex-1" />
        <span className="tabular-nums text-muted">
          {s.memory_current == null
            ? "sin trabajos contenidos"
            : `RAM ${gb(s.memory_current)} / ${gb(max)}${s.cpu_percent != null ? ` · CPU ${s.cpu_percent.toFixed(0)}%` : ""}${s.tasks != null ? ` · ${s.tasks} procesos` : ""}`}
        </span>
      </div>
      <Progress value={pct ?? 0} />
    </div>
  );
}
