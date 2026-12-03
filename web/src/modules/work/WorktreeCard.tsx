import {
  Check, Code2, Download, ExternalLink, GitBranch, Loader2, Play, Plus, ScrollText, Square, Trash2,
} from "lucide-react";
import type { WorktreeView } from "../../api";
import { cn } from "../../lib/cn";
import { Badge, type Tone } from "../../ui/badge";
import { Button, LinkButton } from "../../ui/button";

const HEALTH: Record<string, { tone: Tone; label: string }> = {
  clean: { tone: "ok", label: "limpio" },
  dirty: { tone: "warn", label: "con cambios" },
  missing: { tone: "bad", label: "no existe" },
  offline: { tone: "neutral", label: "offline" },
};
const ORIGIN: Record<string, string> = { raul: "Raul", agent: "agente", cron: "cron", adopted: "externo" };

/** Validation report as already returned by the listing (optional until the validate feature lands). */
type ReportLite = { status: "running" | "ok" | "fail" | "interrupted" | string; checks?: { name: string; ok: boolean }[] };
const REPORT: Record<string, { tone: Tone; label: string }> = {
  ok: { tone: "ok", label: "validado" },
  fail: { tone: "bad", label: "validación falló" },
  running: { tone: "info", label: "validando…" },
  interrupted: { tone: "neutral", label: "validación interrumpida" },
};

export type CardActions = {
  onUse: () => void;
  onAdopt: () => void;
  onDev: () => void;
  onUpdate: () => void;
  onLog: () => void;
  onRm: () => void;
};

export function WorktreeCard({ w, busy, a }: { w: WorktreeView; busy: string | null; a: CardActions }) {
  const spin = (k: string, icon: React.ReactNode) => (busy === k ? <Loader2 className="animate-spin" /> : icon);
  const dis = !!busy;
  const h = HEALTH[w.health] ?? HEALTH.offline;
  const report = (w as WorktreeView & { report?: ReportLite | null }).report ?? null;
  const name = w.branch ?? `(detached) ${w.path.split("/").pop()}`;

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
              {report.checks?.length ? ` ${report.checks.filter((c) => c.ok).length}/${report.checks.length}` : ""}
            </Badge>
          )}
        </div>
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
        {w.editor_url && (
          <LinkButton href={w.editor_url}>
            <Code2 /> VS Code
          </LinkButton>
        )}
        {w.can_update && w.managed && (
          <Button onClick={a.onUpdate} disabled={dis} title="fetch + fast-forward">
            {spin(`upd${w.id}`, <Download />)} Actualizar
          </Button>
        )}
        {/* ── SLOT: "Validar" action goes here (api.validate → poll report). Keep it before the spacer. */}
        <span className="flex-1" />
        <Button variant="ghost" size="icon" className="hover:bg-bad/10 hover:text-bad" onClick={a.onRm} disabled={dis} aria-label="Borrar worktree" title="Borrar worktree">
          {spin(`rm${w.id}`, <Trash2 />)}
        </Button>
      </div>
    </article>
  );
}
