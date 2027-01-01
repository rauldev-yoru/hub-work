import { useState } from "react";
import { ChevronRight, FileDiff, Lock } from "lucide-react";
import { cn } from "../../lib/cn";
import { Empty } from "../../ui/card";
import { Patch } from "./ApprovalCard";
import type { CxDiff } from "./api";

/** Files of the latest turn (live diff or history), each with an expandable patch. */
export function DiffView({ diff, loading }: { diff: CxDiff | null; loading: boolean }) {
  const [open, setOpen] = useState<Record<string, boolean>>({});
  if (!diff) return <div className="min-h-0 flex-1 py-6 text-center text-sm text-muted">{loading ? "Cargando diff…" : "Sin diff."}</div>;
  if (!diff.files.length)
    return (
      <div className="min-h-0 flex-1 overflow-y-auto py-2">
        <Empty>Este hilo no tiene cambios de archivos en sus últimos turnos.</Empty>
      </div>
    );
  const a = diff.files.reduce((s, f) => s + f.additions, 0);
  const d = diff.files.reduce((s, f) => s + f.deletions, 0);
  return (
    <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain py-2" data-diff>
      <div className="mb-2 flex flex-wrap items-center gap-2 px-1 text-sm text-muted">
        <FileDiff className="size-4" />
        {diff.files.length} {diff.files.length === 1 ? "archivo" : "archivos"} ·<span className="text-ok tabular-nums">+{a}</span>
        <span className="text-bad tabular-nums">−{d}</span>
        <span className="ml-auto rounded-full border border-line px-2.5 py-0.5 text-xs">{diff.source === "live" ? "turno en curso" : "último turno con cambios"}</span>
      </div>
      <div className="overflow-hidden rounded-xl border border-line bg-surface">
        {diff.files.map((f) => {
          const on = open[f.path] ?? diff.files.length <= 2;
          return (
            <div key={f.path} className="border-b border-line last:border-b-0">
              <button type="button" aria-expanded={on} onClick={() => setOpen((o) => ({ ...o, [f.path]: !on }))} className="flex min-h-12 w-full items-center gap-2.5 px-3 text-left hover:bg-surface-2">
                <span className="min-w-0 flex-1 truncate font-mono text-[13px]" title={f.path}>
                  {f.path.replace(/\\/g, "/")}
                </span>
                {f.redacted && <Lock className="size-4 shrink-0 text-muted" aria-label="archivo de secretos" />}
                <span className="shrink-0 font-mono text-[13px] text-ok tabular-nums">+{f.additions}</span>
                {f.deletions > 0 && <span className="shrink-0 font-mono text-[13px] text-bad tabular-nums">−{f.deletions}</span>}
                <ChevronRight className={cn("size-4 shrink-0 text-muted transition-transform", on && "rotate-90")} />
              </button>
              {on && f.patch != null && <Patch text={f.patch} className="max-h-96 border-t border-line" />}
            </div>
          );
        })}
      </div>
      {diff.files.some((f) => f.redacted) && <p className="mt-2 px-1 text-xs text-muted">Los archivos de secretos (.env, .npmrc, claves) nunca muestran su contenido.</p>}
    </div>
  );
}
