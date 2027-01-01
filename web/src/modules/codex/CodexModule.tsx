import { useEffect, useMemo, useState } from "react";
import { Loader2, Plus, Radio } from "lucide-react";
import { cn } from "../../lib/cn";
import { navigate } from "../../lib/router";
import { PageHeader } from "../../shell/Page";
import { Badge } from "../../ui/badge";
import { Button } from "../../ui/button";
import { Empty } from "../../ui/card";
import { NewThreadSheet } from "./NewThreadSheet";
import { QuotaCard } from "./QuotaCard";
import { StateCard } from "./StateCard";
import { ApprovalBanner, applyFilter, ThreadList, type Filter } from "./ThreadList";
import { ThreadPane } from "./ThreadPane";
import { useCodexLive, type CodexLive } from "./useCodexLive";
import { isRunning, isWaiting } from "./util";

/**
 * Codex (section Personal): threads of the PC's shared app-server, approvals,
 * composer and quota, live over SSE (docs/architecture.md §8.3.3, D12–D15, D20, D22).
 * Layout (D13): < 1100 px list → thread navigation (`#/codex?thread=<id>`, back
 * button, full-height pane); ≥ 1100 px split (list 400 px + pane). Thread views
 * fill the viewport and scroll inside their own panes, never the page.
 */

const threadFromHash = () => new URLSearchParams(window.location.hash.split("?")[1] ?? "").get("thread");
const open = (id: string | null) => navigate(id ? `/codex?thread=${encodeURIComponent(id)}` : "/codex");

function useWide() {
  const q = "(min-width: 1100px)";
  const [w, setW] = useState(() => window.matchMedia(q).matches);
  useEffect(() => {
    const m = window.matchMedia(q);
    const on = () => setW(m.matches);
    m.addEventListener("change", on);
    return () => m.removeEventListener("change", on);
  }, []);
  return w;
}

function ConnBadge({ live }: { live: CodexLive }) {
  const s = live.status;
  if (live.hubDown) return <Badge tone="bad" dot>sin hub</Badge>;
  if (!s) return null;
  const b =
    s.state === "connected" ? (
      <Badge tone="ok" dot>
        Conectado a la PC
      </Badge>
    ) : s.state === "pc_offline" ? (
      <Badge dot>PC apagada</Badge>
    ) : s.state === "connecting" ? (
      <Badge tone="accent" dot>
        Conectando…
      </Badge>
    ) : s.state === "bridge_down" ? (
      <Badge tone="bad" dot>
        Codex no responde
      </Badge>
    ) : (
      <Badge>no configurado</Badge>
    );
  return (
    <span className="flex items-center gap-2" data-conn={s.state}>
      {b}
      {live.mode === "polling" && (
        <span className="text-muted" title="Sin conexión en vivo: actualizo cada 3 s.">
          <Radio className="size-4" aria-label="sin conexión en vivo" />
        </span>
      )}
    </span>
  );
}

export default function CodexModule() {
  const live = useCodexLive();
  const wide = useWide();
  const [hashThread, setHashThread] = useState<string | null>(threadFromHash);
  const [filter, setFilter] = useState<Filter | null>(null);
  const [project, setProject] = useState("*");
  const [newOpen, setNewOpen] = useState(false);
  const [moreBusy, setMoreBusy] = useState(false);

  // the router drops the query: `?thread=` changes don't remount the module
  useEffect(() => {
    const on = () => window.location.hash.startsWith("#/codex") && setHashThread(threadFromHash());
    window.addEventListener("hashchange", on);
    return () => window.removeEventListener("hashchange", on);
  }, []);

  const s = live.status;
  const connected = s?.state === "connected";
  const notConfigured = s && (!s.configured || s.state === "not_configured");
  const anyActive = live.threads.some((t) => isRunning(t) || isWaiting(t));
  // default filter: Activos when something runs or waits, else Recientes
  const f: Filter = filter ?? (anyActive || live.approvals.length ? "activos" : "recientes");
  const aliases = useMemo(() => live.config?.projects.map((p) => p.alias) ?? [], [live.config]);

  // split view: without a thread in the URL, show the oldest waiting one, else the first row
  const auto = wide && !hashThread ? (live.approvals[0]?.thread_id ?? applyFilter(live.threads, f, project)[0]?.id ?? null) : null;
  const selected = hashThread ?? auto;
  const stale = !connected && live.threads.length > 0;

  const more = async () => {
    setMoreBusy(true);
    try {
      await live.loadMore();
    } finally {
      setMoreBusy(false);
    }
  };

  const header = (
    <PageHeader
      title="Codex"
      subtitle="App de Codex en la PC · hilos compartidos con Hermes"
      actions={
        <>
          <ConnBadge live={live} />
          {!notConfigured && (
            <Button variant="primary" size="lg" onClick={() => setNewOpen(true)} disabled={!connected} data-new>
              <Plus /> Nuevo hilo
            </Button>
          )}
        </>
      }
    />
  );
  const sheet = (
    <NewThreadSheet
      open={newOpen}
      onClose={() => setNewOpen(false)}
      config={live.config}
      onCreated={(id) => {
        setNewOpen(false);
        setFilter("activos");
        live.resync();
        open(id);
      }}
    />
  );
  const stateCard = <StateCard status={s} hubDown={live.hubDown} usage={live.usage} onRetry={live.retry} />;
  const list = (
    <ThreadList
      threads={live.threads}
      filter={f}
      setFilter={setFilter}
      project={project}
      setProject={setProject}
      aliases={aliases}
      selected={wide ? selected : null}
      onSelect={(id) => open(id)}
      stale={stale}
      loading={moreBusy || (!s && !live.hubDown)}
      nextCursor={connected ? live.nextCursor : null}
      onMore={more}
    />
  );
  const paused = live.mode === "polling" && (
    <p className="mb-4 text-[13px] text-muted" data-polling>
      Sin conexión en vivo: actualizo cada {anyActive || live.approvals.length ? "3" : "15"} s.
    </p>
  );

  if (!s && !live.hubDown) return <Loader2 className="mx-auto mt-24 size-6 animate-spin text-muted" />;

  if (notConfigured || (live.hubDown && !s))
    return (
      <>
        {header}
        {stateCard}
      </>
    );

  // ── ≥ 1100 px: split ──
  if (wide)
    return (
      <div className="flex h-[calc(100dvh-var(--chrome-top)-var(--chrome-bottom))] min-h-[560px] flex-col" data-codex-layout="split">
        {header}
        <div className="grid min-h-0 flex-1 grid-cols-[400px_minmax(0,1fr)] gap-5">
          <div className="min-h-0 overflow-y-auto overscroll-contain pr-1 pb-2" data-list-col>
            {stateCard}
            {paused}
            <div className="mb-4">
              <QuotaCard usage={live.usage} />
            </div>
            {list}
          </div>
          {selected ? (
            <ThreadPane key={selected} live={live} id={selected} framed onGone={() => open(null)} />
          ) : (
            <div className="grid place-items-center rounded-2xl border border-dashed border-line p-8 text-center text-sm text-muted">
              {connected ? "Elige un hilo de la lista o crea uno nuevo." : "Los hilos aparecen cuando la PC se conecte."}
            </div>
          )}
        </div>
        {sheet}
      </div>
    );

  // ── < 1100 px: thread view ──
  if (hashThread)
    return (
      <div className={cn("flex h-[calc(100dvh-var(--chrome-top)-var(--chrome-bottom))] min-h-[420px] flex-col gap-3")} data-codex-layout="thread">
        {!connected && (
          <div className="shrink-0">
            <StateCard status={s} hubDown={live.hubDown} usage={live.usage} onRetry={live.retry} />
          </div>
        )}
        <div className="min-h-0 flex-1">
          <ThreadPane key={hashThread} live={live} id={hashThread} framed={false} onBack={() => open(null)} onGone={() => open(null)} />
        </div>
      </div>
    );

  // ── < 1100 px: list ──
  return (
    <div data-codex-layout="list">
      {header}
      {stateCard}
      {paused}
      <ApprovalBanner approvals={live.approvals} threads={live.threads} onOpen={(id) => open(id)} />
      <div className="mb-5">
        <QuotaCard usage={live.usage} />
      </div>
      {connected || live.threads.length ? list : <Empty>Los hilos aparecen cuando la PC se conecte.</Empty>}
      {sheet}
    </div>
  );
}
