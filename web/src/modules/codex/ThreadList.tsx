import { useMemo } from "react";
import { ChevronRight, FolderClosed, Loader2, ShieldAlert } from "lucide-react";
import { cn } from "../../lib/cn";
import { Badge } from "../../ui/badge";
import { Button } from "../../ui/button";
import { Card, Empty } from "../../ui/card";
import type { CxApproval, CxThread } from "./api";
import { ago, approvalAction, baseName, effortLabel, isHubThread, isRunning, isWaiting, modelLabel, rowState, secToMs, threadTitle } from "./util";

export type Filter = "activos" | "recientes" | "hub";

/** Pending approvals banner (list page, oldest first): "Revisar" opens the thread. */
export function ApprovalBanner({ approvals, threads, onOpen }: { approvals: CxApproval[]; threads: CxThread[]; onOpen: (thread: string) => void }) {
  if (!approvals.length) return null;
  const n = approvals.length;
  const shown = approvals.slice(0, 3);
  return (
    <section className="mb-5 rounded-2xl border border-warn/45 bg-warn/[0.045] px-4 py-3.5 sm:px-5" data-banner aria-label="Aprobaciones pendientes">
      <header className="mb-2 flex items-center gap-2.5">
        <ShieldAlert className="size-5 text-warn" />
        <h2 className="flex-1 font-semibold text-warn">
          {n} {n === 1 ? "aprobación pendiente" : "aprobaciones pendientes"}
        </h2>
        <span className="rounded-full border border-warn/40 px-2.5 py-0.5 text-xs text-warn tabular-nums">{ago(approvals[0].received_at)}</span>
      </header>
      <div className="grid grid-cols-[minmax(0,1fr)] gap-2">
        {shown.map((a) => {
          const t = threads.find((x) => x.id === a.thread_id);
          return (
            <div key={a.rid} className="flex items-center gap-3">
              <div className="min-w-0 flex-1">
                <div className="truncate text-[15px] font-medium">
                  {approvalAction(a)} en «{t ? threadTitle(t) : `hilo ${a.thread_id.slice(0, 8)}`}»
                </div>
                {a.command && <div className="truncate font-mono text-[13px] text-muted">{a.command}</div>}
                {a.kind === "file_change" && a.files.length > 0 && <div className="truncate font-mono text-[13px] text-muted">{a.files.map(baseName).join(", ")}</div>}
              </div>
              <Button variant="primary" size="lg" onClick={() => onOpen(a.thread_id)} data-review={a.thread_id}>
                Revisar <ChevronRight />
              </Button>
            </div>
          );
        })}
        {n > shown.length && <div className="text-sm text-muted">y {n - shown.length} más…</div>}
      </div>
    </section>
  );
}

export function Pills<T extends string>({ value, onChange, options, label }: { value: T; onChange: (v: T) => void; options: { value: T; label: React.ReactNode }[]; label: string }) {
  return (
    <div className="inline-flex max-w-full shrink-0 gap-1 overflow-x-auto rounded-xl border border-line bg-surface p-1" role="tablist" aria-label={label}>
      {options.map((o) => (
        <button
          key={o.value}
          type="button"
          role="tab"
          aria-selected={value === o.value}
          onClick={() => onChange(o.value)}
          className={cn(
            "flex min-h-11 shrink-0 items-center gap-2 rounded-lg px-3.5 text-sm font-medium whitespace-nowrap transition-colors",
            value === o.value ? "bg-surface-3 text-ink shadow-sm" : "text-muted hover:text-ink",
          )}
        >
          {o.label}
        </button>
      ))}
    </div>
  );
}

export function applyFilter(threads: CxThread[], f: Filter, project: string) {
  return threads.filter((t) => {
    if (project !== "*" && t.project !== project) return false;
    if (f === "activos") return isRunning(t) || isWaiting(t);
    if (f === "hub") return isHubThread(t);
    return true;
  });
}

export function ThreadList({
  threads,
  filter,
  setFilter,
  project,
  setProject,
  aliases,
  selected,
  onSelect,
  stale,
  loading,
  nextCursor,
  onMore,
}: {
  threads: CxThread[];
  filter: Filter;
  setFilter: (f: Filter) => void;
  project: string;
  setProject: (p: string) => void;
  /** config order */
  aliases: string[];
  selected: string | null;
  onSelect: (id: string) => void;
  stale: boolean;
  loading: boolean;
  nextCursor: string | null;
  onMore: () => void;
}) {
  const active = threads.filter((t) => isRunning(t) || isWaiting(t)).length;
  const present = useMemo(() => aliases.filter((a) => threads.some((t) => t.project === a)), [aliases, threads]);
  const rows = applyFilter(threads, filter, project);
  return (
    <>
      <div className="mb-3 flex flex-wrap gap-2" data-filters>
        <Pills
          label="Filtro"
          value={filter}
          onChange={setFilter}
          options={[
            {
              value: "activos",
              label: (
                <>
                  Activos {active > 0 && <span className="text-warn tabular-nums">{active}</span>}
                </>
              ),
            },
            { value: "recientes", label: "Recientes" },
            { value: "hub", label: "Del hub" },
          ]}
        />
        {present.length > 0 && (
          <Pills label="Proyecto" value={project} onChange={setProject} options={[{ value: "*", label: "Todos" }, ...present.map((a) => ({ value: a, label: a }))]} />
        )}
      </div>
      <Card className={cn("overflow-hidden p-1.5", stale && "opacity-55")} data-thread-list aria-busy={loading}>
        {stale && <div className="px-3 pt-2 pb-1 text-xs text-muted">Sin conexión con la PC: lista de la última vez.</div>}
        {!rows.length && (
          <div className="p-2">
            <Empty>
              {loading
                ? "Cargando hilos…"
                : filter === "activos"
                  ? "Ningún hilo trabajando ni esperando ahora."
                  : filter === "hub"
                    ? "Aún no hay hilos creados desde el hub."
                    : "Sin hilos."}
            </Empty>
          </div>
        )}
        {rows.map((t) => {
          const st = rowState(t);
          const on = t.id === selected;
          const meta = [ago(secToMs(t.updated_at)), modelLabel(t.model), effortLabel(t.effort)].filter(Boolean).join(" · ");
          return (
            <button
              key={t.id}
              type="button"
              onClick={() => onSelect(t.id)}
              aria-current={on ? "true" : undefined}
              data-thread-row={t.id}
              className={cn(
                "flex min-h-[4.25rem] w-full items-center gap-3 rounded-xl border px-3.5 py-2.5 text-left transition-colors",
                on ? "border-accent/55 bg-accent/10" : "border-transparent hover:bg-surface-2",
              )}
            >
              <div className="min-w-0 flex-1">
                <div className="truncate text-[15px] font-medium">{threadTitle(t)}</div>
                <div className="mt-1 flex min-w-0 items-center gap-1.5 text-[13px] text-muted">
                  <FolderClosed className="size-3.5 shrink-0" />
                  {t.project ? <span className="shrink-0 font-mono text-accent-soft">{t.project}</span> : <span className="max-w-[40%] shrink-0 truncate">{baseName(t.cwd) || "sin carpeta"}</span>}
                  <span className="truncate">{meta && ` · ${meta}`}</span>
                </div>
              </div>
              <div className="flex shrink-0 flex-col items-end gap-1">
                <Badge tone={st.tone} dot>
                  {st.label}
                </Badge>
                {t.pending_approvals > 1 && <span className="text-xs text-warn tabular-nums">{t.pending_approvals} aprobaciones</span>}
              </div>
            </button>
          );
        })}
        {nextCursor && (
          <div className="p-1.5">
            <Button className="w-full" onClick={onMore} disabled={loading}>
              {loading ? <Loader2 className="animate-spin" /> : null} Cargar más hilos
            </Button>
          </div>
        )}
      </Card>
    </>
  );
}
