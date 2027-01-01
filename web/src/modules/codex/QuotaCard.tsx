import { Gauge } from "lucide-react";
import { Card, Meter } from "../../ui/card";
import type { CxUsage, RateWindow } from "./api";
import { ago } from "./util";

const WINDOW: Record<number, string> = { 10080: "Cupo semanal", 1440: "Cupo diario", 300: "Cupo de 5 h" };

function resetText(w: RateWindow) {
  if (!w.resetsAt) return null;
  const at = new Date(w.resetsAt * 1000);
  const day = at.toLocaleDateString("es-PE", { weekday: "short", day: "numeric", month: "short" }).replace(/\./g, "").replace(",", "");
  const time = at.toLocaleTimeString("es-PE", { hour: "2-digit", minute: "2-digit", hour12: false });
  const left = Math.max(0, w.resetsAt * 1000 - Date.now()) / 1000;
  const d = Math.floor(left / 86400);
  const h = Math.floor((left % 86400) / 3600);
  const m = Math.floor((left % 3600) / 60);
  const rel = d ? `${d} d ${h} h` : h ? `${h} h ${m} min` : `${m} min`;
  return `Se renueva el ${day}, ${time} (en ${rel})`;
}

/** Weekly quota (primary window; secondary shown too when present). Alerts: step 4.7. */
export function QuotaCard({ usage }: { usage: CxUsage | null }) {
  const rl = usage?.rate_limits;
  const wins = [rl?.primary, rl?.secondary].filter((w): w is RateWindow => !!w);
  if (!usage || !wins.length) return null;
  const exhausted = !!rl?.rateLimitReachedType || usage.raw?.ordinaryUsageAllowed === false;
  return (
    <Card className="px-5 py-4" data-quota>
      {wins.map((w, i) => {
        const pct = Math.round(w.usedPercent);
        return (
          <div key={i} className={i ? "mt-4" : undefined}>
            <div className="mb-3 flex items-center gap-2.5">
              <Gauge className="size-5 shrink-0 text-muted" />
              <h2 className="font-semibold">{(w.windowDurationMins && WINDOW[w.windowDurationMins]) ?? "Cupo"}</h2>
              {i === 0 && rl?.planType && <span className="rounded-full border border-line px-2.5 py-0.5 text-xs text-muted">plan {rl.planType.charAt(0).toUpperCase() + rl.planType.slice(1)}</span>}
              <span className="ml-auto font-display text-3xl font-semibold tabular-nums">
                {exhausted && i === 0 ? "agotado" : pct}
                {!(exhausted && i === 0) && <span className="ml-1 text-base font-normal text-muted">%</span>}
              </span>
            </div>
            <Meter value={exhausted && i === 0 ? 100 : pct} />
            <div className="mt-2.5 flex flex-wrap gap-x-4 gap-y-1 text-[13px] text-muted">
              <span>{resetText(w)}</span>
              {usage.stale && usage.fetched_at && <span className="ml-auto">último dato {ago(usage.fetched_at)}</span>}
            </div>
          </div>
        );
      })}
    </Card>
  );
}
