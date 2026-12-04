import { useEffect, useState } from "react";
import {
  Check, ChevronDown, ChevronRight, Code2, Download, ExternalLink, GitBranch, Loader2, Play, Plus, ScrollText,
  FileDiff, Laptop, Monitor, Pencil, RefreshCw, ShieldCheck, Sparkles, Square, Trash2,
} from "lucide-react";
import { api, type ChangeSet, type Label, type Report, type WorktreeView } from "../../api";
import { cn } from "../../lib/cn";
import { Badge, type Tone } from "../../ui/badge";
import { Button, LinkButton } from "../../ui/button";
import { ActivityRow, Progress, dur } from "../activity/ActivityBits";
import { useActivity } from "../activity/useActivity";

const HEALTH: Record<string, { tone: Tone; label: string }> = {
  clean: { tone: "ok", label: "limpio" },
  dirty: { tone: "warn", label: "con cambios" },
  missing: { tone: "bad", label: "no existe" },
  offline: { tone: "neutral", label: "offline" },
};
const ORIGIN: Record<string, string> = { raul: "Raul", agent: "agente", cron: "cron", adopted: "externo" };

const REPORT: Record<Report["status"], { tone: Tone; label: string }> = {
  ok: { tone: "ok", label: "validado" },
  fail: { tone: "bad", label: "validación falló" },
  running: { tone: "info", label: "validando…" },
  queued: { tone: "warn", label: "validación en cola" },
  interrupted: { tone: "neutral", label: "validación interrumpida" },
};

export type CardActions = {
  onUse: () => void;
  onAdopt: () => void;
  onDev: () => void;
  onOpenPc: () => void;
  onUpdate: () => void;
  onValidate: () => void;
  onLog: () => void;
  onRm: () => void;
  onDiff: () => void;
  onPromote: () => void;
};

/** baseReady: WSL `main` contains the change set's base (undefined = unknown). */
export function WorktreeCard({ w, busy, a, wslOnline = true, baseReady }: { w: WorktreeView; busy: string | null; a: CardActions; wslOnline?: boolean; baseReady?: boolean }) {
  const spin = (k: string, icon: React.ReactNode) => (busy === k ? <Loader2 className="animate-spin" /> : icon);
  const dis = !!busy;
  const h = HEALTH[w.health] ?? HEALTH.offline;
  const report = w.report;
  const name = w.branch ?? `(detached) ${w.path.split("/").pop()}`;
  const { data: act } = useActivity();
  const mine = [...(act?.running ?? []), ...(act?.queued ?? [])].filter((i) => i.worktree_id === w.id);

  return (
    <article
      className={cn(
        "relative flex flex-col overflow-hidden rounded-2xl border bg-surface transition-colors",
        w.active ? "border-accent/60 shadow-[0_0_0_1px_var(--color-accent),0_20px_50px_-30px_var(--color-accent)]" : "border-line",
      )}
    >
      {w.active && <div className="absolute inset-y-0 left-0 w-1 bg-accent" />}
      <div className="flex flex-col gap-3 p-4 sm:p-5">
        {/* identity */}
        <div className="flex items-start gap-3">
          <div className={cn("mt-0.5 grid size-10 shrink-0 place-items-center rounded-xl border", w.active ? "border-accent/40 bg-accent/15 text-accent-soft" : "border-line bg-surface-2 text-muted")}>
            <GitBranch className="size-5" />
          </div>
          <div className="min-w-0 flex-1">
            <div className="flex items-baseline gap-2">
              <h3 className="min-w-0 truncate font-mono text-[15px] font-medium" title={name}>{name}</h3>
              <span className="shrink-0 text-xs text-muted tabular-nums">#{w.id}</span>
            </div>
            <LabelBlock w={w} />
            <div className="mt-0.5 truncate font-mono text-xs text-muted" title={w.path}>
              {w.head ? <span className="text-ink/70">{w.head}</span> : null}
              {w.head ? " · " : ""}
              {w.path}
            </div>
          </div>
        </div>

        {/* status row */}
        <div className="flex flex-wrap items-center gap-1.5">
          {w.active && <Badge tone="accent" dot>activo</Badge>}
          <Badge tone={h.tone}>{h.label}</Badge>
          <Badge>{w.managed ? ORIGIN[w.origin] ?? w.origin : "externo"}</Badge>
          {!!w.unpushed && <Badge tone="warn">{w.unpushed} sin push</Badge>}
          {w.port != null && (
            <Badge tone={w.dev_running ? "ok" : "neutral"} dot={w.dev_running} className="font-mono">
              :{w.port}{w.dev_running ? " corriendo" : ""}
            </Badge>
          )}
          {/* ── SLOT: validation report badge (ok / fail / running). Rendered from listing.report if present. */}
          {report && REPORT[report.status] && (
            <Badge tone={REPORT[report.status].tone} dot className={report.status === "running" ? "animate-pulse" : ""}>
              {REPORT[report.status].label}
              {report.checks.length ? ` ${report.checks.filter((c) => c.ok).length}/${report.checks.length}` : ""}
            </Badge>
          )}
        </div>
        {mine.length > 0 && (
          <div className="grid gap-1.5">
            {mine.map((i) => <ActivityRow key={i.key} it={i} compact />)}
          </div>
        )}
        {report && report.status !== "queued" && <ReportDetail r={report} />}
        {w.changeset && (
          <ChangeSetBox
            c={w.changeset}
            canPromote={w.side === "server"}
            wslOnline={wslOnline}
            baseReady={baseReady}
            busy={busy}
            wid={w.id}
            onDiff={a.onDiff}
            onPromote={a.onPromote}
          />
        )}
      </div>

      {/* actions: primary left, secondary wrap, destructive isolated at the end */}
      <div className="mt-auto flex flex-wrap items-center gap-2 border-t border-line bg-surface-2/40 p-3 sm:px-4">
        {!w.active && (
          <Button onClick={a.onUse} disabled={dis} className="border-accent/40 text-accent-soft hover:bg-accent/15">
            {spin(`use${w.id}`, <Check />)} Activar
          </Button>
        )}
        {!w.managed && (
          <Button onClick={a.onAdopt} disabled={dis} title="Pasa a contar para el tope del proyecto">
            {spin(`adopt${w.id}`, <Plus />)} Gestionar
          </Button>
        )}
        {w.can_dev && (
          <Button variant={w.dev_running ? "default" : w.active ? "primary" : "default"} onClick={a.onDev} disabled={dis}>
            {spin(`dev${w.id}`, w.dev_running ? <Square /> : <Play />)}
            {w.dev_running ? "Parar" : "Levantar"}
          </Button>
        )}
        {w.can_dev && (
          <Button onClick={a.onLog}>
            <ScrollText /> Logs
          </Button>
        )}
        {w.dev_running && w.app_url && (
          <LinkButton href={w.app_url} target="_blank" rel="noreferrer">
            <ExternalLink /> Abrir app
          </LinkButton>
        )}
        {/* "Abrir en PC": works from any device (the hub runs VS Code on Raul's PC via WSL) */}
        <Button
          onClick={a.onOpenPc}
          disabled={dis || !wslOnline}
          title={wslOnline ? "Abre este worktree en VS Code en tu PC" : "PC apagada o WSL inactivo"}
        >
          {spin(`pc${w.id}`, <Monitor />)} {wslOnline ? "Abrir en PC" : "PC apagada"}
        </Button>
        {/* vscode:// only works when this browser runs on the PC: small secondary link, desktop pointers only */}
        {w.editor_url && (
          <a
            href={w.editor_url}
            className="hidden items-center gap-1 self-center rounded-md px-1.5 py-1 text-xs text-muted hover:text-ink [@media(hover:hover)_and_(pointer:fine)_and_(min-width:1024px)]:inline-flex"
            title="Abrir con VS Code en este equipo (vscode://)"
          >
            <Code2 className="size-3.5" /> aquí
          </a>
        )}
        {w.can_update && w.managed && (
          <Button onClick={a.onUpdate} disabled={dis} title="fetch + fast-forward">
            {spin(`upd${w.id}`, <Download />)} Actualizar
          </Button>
        )}
        {w.can_validate && (
          <Button onClick={a.onValidate} disabled={dis || report?.status === "running" || report?.status === "queued"} title="Corre los checks configurados (tsc, lint, tests…)">
            {spin(`val${w.id}`, <ShieldCheck />)} Validar
          </Button>
        )}
        <span className="flex-1" />
        <Button variant="ghost" size="icon" className="hover:bg-bad/10 hover:text-bad" onClick={a.onRm} disabled={dis} aria-label="Borrar worktree" title="Borrar worktree">
          {spin(`rm${w.id}`, <Trash2 />)}
        </Button>
      </div>
    </article>
  );
}

/** AI/manual branch label under the branch name: view, edit (manual wins), regenerate. */
function LabelBlock({ w }: { w: WorktreeView }) {
  const [local, setLocal] = useState<Label | null | undefined>(undefined);
  const [edit, setEdit] = useState(false);
  const [t, setT] = useState("");
  const [s, setS] = useState("");
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState<string | null>(null);
  const l = local !== undefined ? local : w.label ?? null;
  // the poll brings fresh data: drop the optimistic copy when it changes
  useEffect(() => setLocal(undefined), [w.label?.title, w.label?.summary, w.label?.source]);
  const start = () => {
    setT(l?.source === "manual" ? l.title ?? "" : l?.title ?? "");
    setS(l?.summary ?? "");
    setEdit(true);
  };
  const save = async (title: string | null, summary: string | null) => {
    setBusy(true);
    try {
      setLocal(await api.setLabel(w.project, w.id, title, summary));
      setEdit(false);
    } catch (e) {
      setMsg(String((e as Error).message));
    } finally {
      setBusy(false);
    }
  };
  const regen = async () => {
    setBusy(true);
    try {
      await api.regenLabel(w.project, w.id);
      setMsg("Regenerando con IA…");
    } catch (e) {
      setMsg(String((e as Error).message));
    } finally {
      setBusy(false);
    }
  };
  if (edit)
    return (
      <div className="mt-2 grid gap-2">
        <input
          className="min-h-11 rounded-lg border border-line bg-bg px-3 text-sm"
          value={t}
          maxLength={80}
          placeholder="Título corto"
          onChange={(e) => setT(e.target.value)}
          autoFocus
        />
        <textarea
          className="min-h-16 rounded-lg border border-line bg-bg px-3 py-2 text-sm"
          value={s}
          maxLength={300}
          placeholder="De qué trata la rama (1-2 líneas)"
          onChange={(e) => setS(e.target.value)}
        />
        <div className="flex flex-wrap gap-2">
          <Button variant="primary" disabled={busy} onClick={() => save(t, s)}>
            {busy ? <Loader2 className="animate-spin" /> : <Check />} Guardar
          </Button>
          {l?.source === "manual" && (
            <Button disabled={busy} onClick={() => save(null, null)} title="Vuelve a mostrar la etiqueta de la IA">
              Quitar manual
            </Button>
          )}
          <Button variant="ghost" onClick={() => setEdit(false)}>Cancelar</Button>
        </div>
      </div>
    );
  return (
    <div className="group mt-1 flex items-start gap-1.5">
      <div className="min-w-0 flex-1">
        {l?.title ? (
          <div className="flex items-center gap-1.5 text-sm font-medium text-ink">
            {l.source === "ai" && <Sparkles className="size-3.5 shrink-0 text-accent-soft" aria-label="generado por IA" />}
            <span className="truncate" title={l.title}>{l.title}</span>
            {l.stale && <span className="shrink-0 text-[11px] text-muted">(actualizando)</span>}
          </div>
        ) : (
          <div className="text-xs text-muted">{l?.error ? "Sin etiqueta (IA no disponible)" : "Sin etiqueta todavía"}</div>
        )}
        {l?.summary && <p className="line-clamp-2 text-xs text-muted" title={l.summary}>{l.summary}</p>}
        {msg && <p className="text-[11px] text-muted">{msg}</p>}
      </div>
      <button
        className="grid size-9 shrink-0 place-items-center rounded-md text-muted hover:bg-surface-2 hover:text-ink"
        onClick={start}
        aria-label="Editar etiqueta"
        title="Editar título y descripción"
      >
        <Pencil className="size-4" />
      </button>
      <button
        className="grid size-9 shrink-0 place-items-center rounded-md text-muted hover:bg-surface-2 hover:text-ink disabled:opacity-50"
        onClick={regen}
        disabled={busy}
        aria-label="Regenerar etiqueta con IA"
        title="Regenerar con IA"
      >
        {busy ? <Loader2 className="size-4 animate-spin" /> : <RefreshCw className="size-4" />}
      </button>
    </div>
  );
}

/** "cambio listo": diff captured on the server, ready to be promoted to WSL. */
function ChangeSetBox(p: {
  c: ChangeSet; canPromote: boolean; wslOnline: boolean; baseReady?: boolean; busy: string | null; wid: number;
  onDiff: () => void; onPromote: () => void;
}) {
  const { c } = p;
  const promoted = c.promoted_to != null;
  const promoting = c.promote_status === "running";
  const failed = c.promote_status === "fail" || c.promote_status === "interrupted";
  const STEP: Record<string, string> = { preflight: "comprobando WSL", worktree: "creando worktree", apply: "aplicando el cambio", node_modules: "node_modules (npm ci contenido)" };
  return (
    <div className={cn("rounded-xl border p-3 text-xs", promoted ? "border-line bg-bg/40" : "border-accent/40 bg-accent/8")}>
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
        <FileDiff className="size-4 text-accent-soft" />
        <span className="text-sm font-medium text-ink">
          Cambio listo: {c.files.length} {c.files.length === 1 ? "archivo" : "archivos"}
        </span>
        <span className="font-mono text-ok">+{c.insertions}</span>
        <span className="font-mono text-bad">−{c.deletions}</span>
        <span className="text-muted">· base <span className="font-mono">{c.base.slice(0, 10)}</span></span>
        {promoted && <Badge tone="ok" dot>en WSL #{c.promoted_to}</Badge>}
        {promoting && <Badge tone="info" dot>promoviendo…</Badge>}
      </div>
      <div className="mt-1 truncate font-mono text-muted" title={c.files.join("\n")}>{c.files.join(" · ")}</div>
      {promoting && (
        <div className="mt-2 grid gap-1.5" aria-live="polite">
          <div className="flex items-center gap-2 text-muted">
            <Loader2 className="size-3.5 animate-spin text-info" />
            Promoviendo a WSL · {STEP[c.promote_step ?? ""] ?? c.promote_step ?? "…"}
            {c.promote_started && <PromoteClock since={c.promote_started} />}
          </div>
          <Progress value={null} />
        </div>
      )}
      {failed && !promoting && c.promote_message && (
        <div className="mt-2 rounded-lg border border-bad/40 bg-bad/10 p-2 whitespace-pre-wrap text-bad">{c.promote_message}</div>
      )}
      {c.promote_status === "ok" && c.promote_message && (
        <div className="mt-2 rounded-lg border border-warn/40 bg-warn/10 p-2 whitespace-pre-wrap text-warn">Avisos: {c.promote_message}</div>
      )}
      <div className="mt-2 flex flex-wrap gap-2">
        <Button onClick={p.onDiff}><FileDiff /> Ver diff</Button>
        {p.canPromote && !promoted && (
          <Button
            variant="primary"
            onClick={p.onPromote}
            disabled={!!p.busy || !p.wslOnline || promoting || p.baseReady === false}
            title={
              !p.wslOnline ? "El PC está apagado: enciéndelo para promover"
              : p.baseReady === false ? "WSL main no contiene la base del cambio: usa 'Actualizar main' (WSL) arriba"
              : "Crea la rama en un worktree de WSL con el cambio sin commitear"
            }
          >
            {p.busy === `prom${p.wid}` || promoting ? <Loader2 className="animate-spin" /> : <Laptop />} {failed ? "Reintentar promover" : "Promover a WSL"}
          </Button>
        )}
        {p.canPromote && !promoted && !p.wslOnline && <span className="self-center text-muted">PC offline</span>}
        {p.canPromote && !promoted && !promoting && p.wslOnline && p.baseReady === false && (
          <span className="self-center text-warn">WSL main no contiene la base: «Actualizar main» (WSL)</span>
        )}
      </div>
    </div>
  );
}

function PromoteClock({ since }: { since: number }) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(t);
  }, []);
  return <span className="tabular-nums">· {dur(Math.max(0, now - since * 1000))}</span>;
}

const secs = (ms: number) => `${(ms / 1000).toFixed(1)}s`;
// eslint-disable-next-line no-control-regex
const stripAnsi = (s: string) => s.replace(/\x1b\[[0-9;?]*[A-Za-z]/g, "");

/** Expandable per-check report: summary line → checks → output tail (ANSI stripped). */
function ReportDetail({ r }: { r: Report }) {
  const [open, setOpen] = useState(false);
  const [show, setShow] = useState<string | null>(null);
  const when = new Date((r.finished_at ?? r.started_at) * 1000).toLocaleString();
  return (
    <div className="rounded-xl border border-line bg-bg/40 text-xs">
      <button
        className="flex min-h-11 w-full flex-wrap items-center gap-x-2 gap-y-1 px-3 py-2 text-left text-muted hover:text-ink"
        onClick={() => setOpen(!open)}
        aria-expanded={open}
      >
        {open ? <ChevronDown className="size-4" /> : <ChevronRight className="size-4" />}
        <span>Reporte #{r.id} · <span className="font-mono">{r.head ?? "?"}</span> · {when}</span>
        {r.checks.map((c) => (
          <span key={c.name} className={cn("font-mono", c.ok ? "text-ok" : "text-bad")}>
            {c.name} {c.ok ? "✔" : "✘"} {secs(c.duration_ms)}
          </span>
        ))}
      </button>
      {open && (
        <div className="grid gap-1 border-t border-line px-3 py-2">
          {r.checks.length === 0 && r.status !== "running" && <div className="text-muted">Sin checks.</div>}
          {r.checks.map((c) => (
            <div key={c.name}>
              <button
                className="flex min-h-9 w-full flex-wrap items-center gap-2 text-left font-mono hover:text-ink"
                onClick={() => setShow(show === c.name ? null : c.name)}
                aria-expanded={show === c.name}
              >
                <span className={c.ok ? "text-ok" : "text-bad"}>{c.ok ? "✔" : "✘"}</span>
                <b>{c.name}</b>
                <span className="text-muted">exit {c.code} · {secs(c.duration_ms)} · {c.cmd}</span>
              </button>
              {show === c.name && (
                <pre className="mt-1 max-h-80 overflow-auto rounded-lg border border-line bg-bg p-3 font-mono text-[11px] leading-relaxed whitespace-pre-wrap text-muted">
                  {stripAnsi(c.tail) || "(sin salida)"}
                </pre>
              )}
            </div>
          ))}
          {r.status === "running" && (
            <div className="flex items-center gap-2 text-muted"><Loader2 className="size-3.5 animate-spin" /> ejecutando el siguiente check…</div>
          )}
        </div>
      )}
    </div>
  );
}
