import { useMemo, useState } from "react";
import { Box, ExternalLink, RefreshCw, Search } from "lucide-react";
import { usePoll } from "../../lib/usePoll";
import { cn } from "../../lib/cn";
import { Card, Empty, SectionTitle } from "../../ui/card";
import { Button } from "../../ui/button";
import { Badge, type Tone } from "../../ui/badge";
import { PageHeader, ErrorBox, Segmented } from "../../shell/Page";
import { homelab, type Service, type ServiceStatus } from "./api";

const TONE: Record<ServiceStatus, Tone> = { up: "ok", down: "bad", timeout: "warn", degraded: "warn", unknown: "neutral" };
const GROUP: Record<string, string> = { ai: "IA", infra: "Infraestructura", tools: "Herramientas", media: "Media", otros: "Otros" };
const LABEL: Record<ServiceStatus, string> = { up: "activo", down: "caído", timeout: "lento", degraded: "degradado", unknown: "?" };

export default function ServicesModule() {
  const st = usePoll(() => homelab.status(), 15000);
  const ev = usePoll(() => homelab.events(), 60000);
  const [q, setQ] = useState("");
  const [filter, setFilter] = useState<"all" | "down">("all");
  const sum = st.data?.summary;

  const groups = useMemo(() => {
    const m = new Map<string, Service[]>();
    for (const s of st.data?.services ?? []) {
      if (filter === "down" && s.status === "up") continue;
      if (q && !`${s.name} ${s.description} ${s.tailnet_port ?? ""}`.toLowerCase().includes(q.toLowerCase())) continue;
      m.set(s.group || "otros", [...(m.get(s.group || "otros") ?? []), s]);
    }
    return [...m.entries()].sort((a, b) => a[0].localeCompare(b[0]));
  }, [st.data, q, filter]);

  return (
    <>
      <PageHeader
        title="Servicios"
        subtitle={sum ? `${sum.services_up}/${sum.services_total} activos · ${sum.containers_running}/${sum.containers_total} contenedores` : "Tailscale serve y contenedores"}
        actions={
          <Button onClick={() => st.reload()} aria-label="Actualizar">
            <RefreshCw className={st.loading ? "animate-spin" : ""} /> Actualizar
          </Button>
        }
      />
      {st.error && <ErrorBox>{st.error}</ErrorBox>}
      <div className="mb-5 flex flex-wrap items-center gap-3">
        <label className="relative min-w-56 flex-1">
          <Search className="pointer-events-none absolute top-1/2 left-3.5 size-4 -translate-y-1/2 text-muted" />
          <input
            value={q}
            onChange={(e) => setQ(e.target.value)}
            placeholder="Buscar servicio o puerto"
            className="h-11 w-full rounded-xl border border-line bg-surface pr-3 pl-10 text-sm outline-none placeholder:text-muted/70 focus:border-accent/60"
          />
        </label>
        <Segmented
          value={filter}
          onChange={setFilter}
          options={[
            { value: "all", label: "Todos" },
            { value: "down", label: `Con problemas${sum ? ` (${sum.services_total - sum.services_up})` : ""}` },
          ]}
        />
      </div>

      <div className="grid gap-6">
        {groups.length === 0 && !st.loading && <Empty>No hay servicios que coincidan.</Empty>}
        {groups.map(([g, items]) => (
          <section key={g}>
            <div className="mb-3 flex items-center gap-2 text-xs font-semibold tracking-[0.12em] text-muted uppercase">
              {GROUP[g] ?? g} <span className="font-normal tabular-nums">· {items.length}</span>
            </div>
            <div className="grid gap-3 sm:grid-cols-2 xl:grid-cols-3">
              {items.map((s) => (
                <ServiceCard key={s.url + s.name} s={s} />
              ))}
            </div>
          </section>
        ))}

        <div className="grid gap-4 lg:grid-cols-2">
          <Card className="p-5">
            <SectionTitle icon={<Box />}>Contenedores</SectionTitle>
            <ul className="divide-y divide-line">
              {(st.data?.containers ?? []).map((c) => (
                <li key={c.name} className="flex min-h-12 items-center gap-3 py-2">
                  <span className={cn("size-2 shrink-0 rounded-full", c.running ? "bg-ok" : "bg-bad")} />
                  <div className="min-w-0 flex-1">
                    <div className="truncate font-mono text-sm">{c.name}</div>
                    <div className="truncate text-xs text-muted">{c.image}</div>
                  </div>
                  <span className="shrink-0 text-xs text-muted">{c.status}</span>
                </li>
              ))}
            </ul>
          </Card>
          <Card className="p-5">
            <SectionTitle>Últimos cambios de estado</SectionTitle>
            <ul className="divide-y divide-line">
              {(ev.data?.events ?? []).slice(0, 12).map((e, i) => (
                <li key={i} className="flex min-h-11 items-center gap-3 py-2 text-sm">
                  <Badge tone={TONE[e.status] ?? "neutral"} dot>{LABEL[e.status] ?? e.status}</Badge>
                  <span className="min-w-0 flex-1 truncate">{e.service}</span>
                  <span className="shrink-0 text-xs text-muted tabular-nums">{fmtAgo(e.ts)}</span>
                </li>
              ))}
              {ev.data && ev.data.events.length === 0 && <li className="py-3 text-sm text-muted">Sin cambios en 7 días.</li>}
            </ul>
          </Card>
        </div>
      </div>
    </>
  );
}

function ServiceCard({ s }: { s: Service }) {
  const inner = (
    <>
      <div className="flex items-center gap-2">
        <span className={cn("size-2.5 shrink-0 rounded-full", { up: "bg-ok", down: "bg-bad", timeout: "bg-warn", degraded: "bg-warn", unknown: "bg-muted" }[s.status])} />
        <span className="min-w-0 flex-1 truncate font-medium">{s.name}</span>
        {!s.linkless && <ExternalLink className="size-4 shrink-0 text-muted" />}
      </div>
      <div className="mt-1 line-clamp-1 text-sm text-muted">{s.description || "—"}</div>
      <div className="mt-3 flex flex-wrap items-center gap-2">
        {s.tailnet_port && <Badge className="font-mono">:{s.tailnet_port}</Badge>}
        {s.status !== "up" && <Badge tone={TONE[s.status]}>{LABEL[s.status]}{s.code ? ` · ${s.code}` : ""}</Badge>}
        {s.latency_ms != null && s.status === "up" && <span className="ml-auto text-xs text-muted tabular-nums">{s.latency_ms} ms</span>}
      </div>
    </>
  );
  const cls = "block min-h-24 rounded-2xl border border-line bg-surface p-4 transition-colors";
  return s.linkless ? (
    <div className={cls}>{inner}</div>
  ) : (
    <a href={s.url} target="_blank" rel="noreferrer" className={cn(cls, "hover:border-accent/50 active:bg-surface-2")}>
      {inner}
    </a>
  );
}

function fmtAgo(ts: number) {
  const m = Math.round((Date.now() / 1000 - ts) / 60);
  if (m < 60) return `hace ${m} min`;
  const h = Math.round(m / 60);
  return h < 48 ? `hace ${h} h` : `hace ${Math.round(h / 24)} d`;
}
