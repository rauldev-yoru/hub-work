import { Activity } from "lucide-react";
import { cn } from "../../lib/cn";
import { Link } from "../../lib/router";
import { SectionSummary } from "../../shell/sections";
import { Badge } from "../../ui/badge";
import { Progress } from "./ActivityBits";
import { useActivity } from "./useActivity";

/** Mean progress of running items with an ETA (null → indeterminate). */
function summary(d: ReturnType<typeof useActivity>["data"]) {
  const run = d?.running ?? [];
  const known = run.filter((r) => r.progress != null);
  return { n: run.length, q: d?.queued.length ?? 0, p: known.length ? known.reduce((a, r) => a + (r.progress ?? 0), 0) / known.length : null };
}

/** Global indicator: fixed chip top-right on every screen (rail-independent). */
export function ActivityIndicator() {
  const { data } = useActivity();
  const { n, q, p } = summary(data);
  const on = n + q > 0;
  return (
    <Link
      to="/actividad"
      aria-label={`Actividad: ${n} corriendo, ${q} en cola`}
      className={cn(
        "flex min-h-11 items-center gap-2 rounded-full border px-3 text-sm backdrop-blur transition-colors",
        on ? "border-info/40 bg-surface/90 text-ink" : "border-line bg-surface/70 text-muted hover:text-ink",
      )}
    >
      <Activity className={cn("size-4", on && "text-info")} />
      <span className="tabular-nums">{n}{q ? ` +${q}` : ""}</span>
      {on && <Progress value={p} className="w-14" />}
    </Link>
  );
}

export function ActivityStatus() {
  const { data } = useActivity();
  if (!data) return null;
  const { n, q } = summary(data);
  return n + q ? (
    <Badge tone="info" dot className="tabular-nums">{n} corriendo{q ? ` · ${q} en cola` : ""}</Badge>
  ) : (
    <Badge>sin actividad</Badge>
  );
}

/** Trabajo section summary on Home: jobs running / queued. */
export function ActivitySummary() {
  const { data } = useActivity();
  if (!data) return null;
  const { n, q } = summary(data);
  return <SectionSummary>{n + q ? `${n} en curso${q ? ` · ${q} en cola` : ""}` : "sin actividad"}</SectionSummary>;
}
