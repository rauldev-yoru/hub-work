import { useEffect, useState } from "react";
import { ShieldAlert } from "lucide-react";
import { navigate } from "../../lib/router";
import { AttentionDot, SectionSummary } from "../../shell/sections";
import { Badge } from "../../ui/badge";
import { pendingCount, useOverview } from "./overview";

/**
 * Shell pieces of the Codex module (main chunk, no module code): they only read
 * the overview store (ids / states / kinds), never names or prompts — the
 * global chip shows on work pages too (D12), so it carries a count only.
 */

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

/** D12: global chip, only while an approval is pending (count, no names). */
export function CodexChip() {
  const o = useOverview();
  const n = pendingCount(o);
  if (!n) return null;
  const first = o!.approvals[0];
  return (
    <button
      type="button"
      data-codex-chip
      onClick={() => navigate(`/codex?thread=${encodeURIComponent(first.thread)}`)}
      aria-label={`Codex: ${plural(n, "aprobación pendiente", "aprobaciones pendientes")}`}
      className="flex min-h-11 items-center gap-2 rounded-full border border-warn/45 bg-warn/10 px-3 text-sm font-medium text-warn backdrop-blur transition-colors hover:bg-warn/15"
    >
      <ShieldAlert className="size-4" />
      <span className="tabular-nums">
        Codex<span className="max-sm:hidden"> · {plural(n, "aprobación", "aprobaciones")}</span>
        <span className="sm:hidden"> · {n}</span>
      </span>
    </button>
  );
}

/** Amber dot on the Personal switcher button while an approval waits. */
export function CodexAttention() {
  const n = pendingCount(useOverview());
  return n ? <AttentionDot label={plural(n, "aprobación de Codex pendiente", "aprobaciones de Codex pendientes")} /> : null;
}

/** Personal section summary on Home. */
export function CodexSummary() {
  const o = useOverview();
  if (!o || !o.configured) return null;
  const n = o.approvals.length;
  const run = o.threads.filter((t) => t.state === "running").length;
  if (o.state !== "connected") return <SectionSummary>{o.state === "pc_offline" ? "PC apagada" : "Codex sin conexión"}</SectionSummary>;
  return <SectionSummary>{n ? plural(n, "aprobación pendiente", "aprobaciones pendientes") : run ? plural(run, "hilo trabajando", "hilos trabajando") : "sin pendientes"}</SectionSummary>;
}

// quota of the Home tile: one GET per minute at most (the hub caches it ≤ 60 s)
let quota: { at: number; p: Promise<number | null> } | null = null;
const usedPct = () => {
  if (!quota || Date.now() - quota.at > 60_000)
    quota = {
      at: Date.now(),
      p: fetch("/api/codex/usage")
        .then((r) => (r.ok ? r.json() : null))
        .then((d) => (typeof d?.rate_limits?.primary?.usedPercent === "number" ? Math.round(d.rate_limits.primary.usedPercent) : null))
        .catch(() => null),
    };
  return quota.p;
};

/** Home tile badges: approvals / running / connection + weekly quota. */
export function CodexStatus() {
  const o = useOverview();
  const [pct, setPct] = useState<number | null>(null);
  useEffect(() => {
    let alive = true;
    usedPct().then((v) => alive && setPct(v));
    return () => {
      alive = false;
    };
  }, []);
  if (!o) return null;
  if (!o.configured) return <Badge>no configurado</Badge>;
  const n = o.approvals.length;
  const run = o.threads.filter((t) => t.state === "running").length;
  const main =
    o.state !== "connected" ? (
      <Badge tone={o.state === "bridge_down" ? "bad" : "neutral"} dot>
        {o.state === "pc_offline" ? "PC apagada" : o.state === "connecting" ? "conectando" : "sin conexión"}
      </Badge>
    ) : n ? (
      <Badge tone="warn" dot className="tabular-nums">
        {plural(n, "aprobación", "aprobaciones")}
      </Badge>
    ) : run ? (
      <Badge tone="accent" dot className="tabular-nums">
        {run} trabajando
      </Badge>
    ) : (
      <Badge tone="ok" dot>
        conectado
      </Badge>
    );
  return (
    <div className="flex flex-col items-end gap-1.5" data-codex-status>
      {main}
      {pct != null && <Badge tone={pct >= 90 ? "bad" : pct >= 75 ? "warn" : "neutral"} className="tabular-nums">cupo {pct} %</Badge>}
    </div>
  );
}
