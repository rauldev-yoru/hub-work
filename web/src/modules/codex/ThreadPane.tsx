import { useCallback, useEffect, useRef, useState } from "react";
import { Archive, ArrowLeft, FileDiff, FolderClosed, Loader2, MessagesSquare, Monitor, MoreHorizontal, Pencil } from "lucide-react";
import { cn, errText } from "../../lib/cn";
import { HubError } from "../../lib/http";
import { Button } from "../../ui/button";
import { Sheet } from "../../ui/sheet";
import { useToast } from "../../ui/toast";
import { ApprovalCard } from "./ApprovalCard";
import { cx, type CxApproval, type CxDetail, type CxDiff, type CxMsg, type Decision } from "./api";
import { Composer } from "./Composer";
import { DiffView } from "./DiffView";
import { Messages, type PendingPrompt } from "./Messages";
import { Pills } from "./ThreadList";
import { refreshOverview } from "./overview";
import type { CodexLive, LiveEvent } from "./useCodexLive";
import { effortLabel, isRunning, isWaiting, modelLabel, secToMs, threadTitle } from "./util";

const PAGE = 20;
const MAX_N = 200;
const DONE: Record<Decision, string> = {
  accept: "Aprobado",
  acceptForSession: "Aprobado para el resto de la sesión",
  decline: "Rechazado",
  cancel: "Turno cancelado",
};

/**
 * One thread: header, approval card pinned on top (own scroll inside), messages
 * oldest-first in their own scroll box, composer at the bottom. The pane fills
 * its parent's height: the PAGE never scrolls (OpenCode lesson).
 */
export function ThreadPane({ live, id, onBack, framed, onGone }: { live: CodexLive; id: string; onBack?: () => void; framed: boolean; onGone: () => void }) {
  const toast = useToast();
  const [detail, setDetail] = useState<CxDetail | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [msgs, setMsgs] = useState<CxMsg[]>([]);
  const [n, setN] = useState(PAGE);
  const [canMore, setCanMore] = useState(false);
  const [loadingMsgs, setLoadingMsgs] = useState(true);
  const [loadingMore, setLoadingMore] = useState(false);
  const [stream, setStream] = useState<{ item: string | null; text: string } | null>(null);
  const [pending, setPending] = useState<PendingPrompt[]>([]);
  const [tab, setTab] = useState<"msgs" | "diff">("msgs");
  const [diff, setDiff] = useState<CxDiff | null>(null);
  const [diffLoading, setDiffLoading] = useState(false);
  const [since, setSince] = useState<number | null>(null);
  const [menu, setMenu] = useState(false);
  const [renaming, setRenaming] = useState(false);
  const [archiving, setArchiving] = useState(false);
  const nRef = useRef(n);
  nRef.current = n;

  const connected = live.status?.state === "connected";
  const row = live.threads.find((t) => t.id === id) ?? detail?.thread ?? null;
  const approvals = live.approvals.filter((a) => a.thread_id === id);
  const running = !!row && (isRunning(row) || (detail?.live?.turn?.status === "inProgress" && !row.turn));
  const waiting = approvals.length > 0 || (!!row && isWaiting(row));

  const loadDetail = useCallback(async () => {
    try {
      const d = await cx.thread(id);
      setDetail(d);
      setErr(null);
      const t = d.thread.turn ?? d.live?.turn;
      if (t?.status === "inProgress") {
        const ev = d.events.find((e) => e.kind === "turn_started" && e.data.turn === t.id);
        if (ev) setSince(ev.at);
      }
    } catch (e) {
      if (e instanceof HubError && e.status === 404) setErr("Este hilo ya no existe en la app.");
      else if (!(e instanceof HubError && e.status === 503)) setErr(errText(e));
    }
  }, [id]);

  const loadMsgs = useCallback(async () => {
    const want = nRef.current;
    try {
      const r = await cx.messages(id, want);
      const list = [...r.messages].reverse();
      setMsgs(list);
      setCanMore(r.messages.length >= want && want < MAX_N);
      // the turn in progress (newest turn entry) gives the start time when no event did
      const cur = r.messages.find((m) => m.type === "turn") as Extract<CxMsg, { type: "turn" }> | undefined;
      if (cur?.status === "inProgress" && cur.started_at) setSince((s) => s ?? secToMs(cur.started_at));
      // optimistic user bubbles end once the real message is in the history
      const users = new Set(list.filter((m) => m.type === "user").map((m) => (m as { text: string }).text.trim()));
      setPending((p) => p.filter((x) => !users.has(x.text.trim())));
    } catch {
      /* state card / toast cover connection errors */
    } finally {
      setLoadingMsgs(false);
    }
  }, [id]);

  const loadDiff = useCallback(async () => {
    setDiffLoading(true);
    try {
      setDiff(await cx.diff(id));
    } catch {
      /* keep the last one */
    } finally {
      setDiffLoading(false);
    }
  }, [id]);

  // first load (the pane is keyed by thread id)
  useEffect(() => {
    if (!connected) return;
    loadDetail();
    loadMsgs();
    loadDiff();
  }, [connected, loadDetail, loadMsgs, loadDiff]);

  // live events of this thread (subscribe through the stable `onEvent`; pending
  // debounced reloads are only cancelled when the pane unmounts)
  const timers = useRef<Record<string, ReturnType<typeof setTimeout>>>({});
  useEffect(() => {
    const ts = timers.current;
    return () => Object.values(ts).forEach(clearTimeout);
  }, []);
  const onEvent = live.onEvent;
  useEffect(() => {
    const later = (k: string, ms: number, f: () => void) => {
      clearTimeout(timers.current[k]);
      timers.current[k] = setTimeout(f, ms);
    };
    return onEvent((ev: LiveEvent) => {
      if (ev.kind === "resync") {
        later("detail", 50, loadDetail);
        later("msgs", 50, loadMsgs);
        later("diff", 50, loadDiff);
        return;
      }
      if (ev.kind === "poll") {
        later("detail", 50, loadDetail);
        later("msgs", 50, loadMsgs);
        return;
      }
      if (ev.thread !== id) return;
      const d = ev.data as Record<string, unknown>;
      switch (ev.kind) {
        case "agent_delta": {
          const item = (d.item as string | null) ?? null;
          const delta = String(d.delta ?? "");
          setStream((s) => (s && s.item === item ? { item, text: s.text + delta } : { item, text: delta }));
          break;
        }
        case "item_started":
          later("msgs", 600, loadMsgs);
          break;
        case "item_completed":
          later("msgs", 300, async () => {
            await loadMsgs();
            if (d.type === "agent") setStream(null);
          });
          break;
        case "turn_started":
          setSince(ev.at);
          later("detail", 200, loadDetail);
          later("msgs", 400, loadMsgs);
          break;
        case "turn_completed":
          later("msgs", 150, async () => {
            await loadMsgs();
            setStream(null);
          });
          later("detail", 200, loadDetail);
          later("diff", 300, loadDiff);
          setSince(null);
          break;
        case "diff":
          later("diff", 1000, loadDiff);
          break;
        case "status":
        case "name":
          later("detail", 300, loadDetail);
          break;
      }
    });
  }, [id, onEvent, loadDetail, loadMsgs, loadDiff]);

  const reply = async (a: CxApproval, d: Decision) => {
    try {
      await cx.reply(a.rid, d);
      live.dropApproval(a.rid);
      toast(DONE[d]);
    } catch (e) {
      if (e instanceof HubError && e.status === 404) {
        // first answer wins (app or another tablet): the card closes itself
        live.dropApproval(a.rid);
        toast("Esta aprobación ya se respondió en la app de la PC.");
        live.resync();
      } else toast(errText(e), true);
    } finally {
      refreshOverview();
    }
  };

  const send = async (text: string) => {
    const key = Date.now();
    const wasRunning = running;
    setPending((p) => [...p, { key, text, steer: wasRunning }]);
    try {
      const r = await cx.prompt(id, text);
      if (r.mode === "steer" && !wasRunning) toast("El hilo tiene un turno en curso: tu mensaje se envió como redirección.");
      else if (r.mode === "steer") toast("Redirigido: se suma al turno en curso.");
      else {
        live.patchThread(id, { status: "active", turn: { id: r.turn_id, status: "inProgress", error: null } });
        setSince((s) => s ?? Date.now());
      }
      setTimeout(() => setPending((p) => p.filter((x) => x.key !== key)), 30_000);
      loadMsgs();
      return true;
    } catch (e) {
      setPending((p) => p.filter((x) => x.key !== key));
      toast(errText(e), true);
      return false;
    }
  };

  const interrupt = async () => {
    try {
      await cx.interrupt(id);
      toast("Turno interrumpido");
      loadDetail();
    } catch (e) {
      toast(errText(e), true);
    }
  };

  const [focusing, setFocusing] = useState(false);
  const focus = async () => {
    setFocusing(true);
    try {
      await cx.focus(id);
      toast("Hilo abierto en la app de la PC");
    } catch (e) {
      toast(errText(e), true);
    } finally {
      setFocusing(false);
    }
  };

  const title = row ? threadTitle(row) : "Hilo";
  const meta = [modelLabel(row?.model), effortLabel(row?.effort)].filter(Boolean).join(" · ");
  const diffN = diff?.files.length ?? 0;
  const disabled = !connected ? "Sin conexión con la PC" : null;

  return (
    <div className={cn("flex h-full min-h-0 min-w-0 flex-col gap-3", framed && "rounded-2xl border border-line bg-surface p-4")} data-thread-pane={id}>
      <header className="flex shrink-0 flex-wrap items-start gap-x-3 gap-y-2.5">
        {onBack && (
          <Button size="icon" onClick={onBack} aria-label="Volver a la lista" data-back>
            <ArrowLeft />
          </Button>
        )}
        <div className="min-w-0 flex-1 basis-48">
          <h2 className="truncate text-xl font-semibold tracking-tight" title={title} data-thread-title>
            {title}
          </h2>
          <div className="mt-0.5 flex min-w-0 items-center gap-1.5 text-[13px] text-muted">
            <FolderClosed className="size-3.5 shrink-0" />
            <span className="shrink-0 font-mono text-accent-soft">{row?.project ?? "sin proyecto"}</span>
            {meta && <span className="truncate"> · {meta}</span>}
          </div>
        </div>
        <div className="ml-auto flex items-center gap-2 max-[820px]:basis-full max-[820px]:justify-end">
          <Pills
            label="Vista"
            value={tab}
            onChange={setTab}
            options={[
              { value: "msgs", label: (<><MessagesSquare /> <span className="max-[480px]:hidden">Mensajes</span></>) },
              {
                value: "diff",
                label: (
                  <>
                    <FileDiff /> <span className="max-[480px]:hidden">Diff</span>
                    {diffN > 0 && <span className="rounded-full border border-line px-1.5 text-xs tabular-nums">{diffN}</span>}
                  </>
                ),
              },
            ]}
          />
          <Button onClick={focus} disabled={focusing || !connected} data-focus>
            {focusing ? <Loader2 className="animate-spin" /> : <Monitor />} <span className="max-[480px]:hidden">Abrir en PC</span>
          </Button>
          <div className="relative">
            <Button size="icon" onClick={() => setMenu(!menu)} aria-label="Más acciones" aria-expanded={menu} data-more>
              <MoreHorizontal />
            </Button>
            {menu && (
              <>
                <div className="fixed inset-0 z-20" onClick={() => setMenu(false)} />
                <div className="anim-fade absolute top-12 right-0 z-30 w-52 rounded-2xl border border-line bg-surface-2 p-1.5 shadow-2xl" role="menu">
                  <button type="button" role="menuitem" disabled={!connected} onClick={() => (setMenu(false), setRenaming(true))} className="flex min-h-11 w-full items-center gap-2.5 rounded-xl px-3 text-left text-sm hover:bg-surface-3 disabled:opacity-40" data-rename>
                    <Pencil className="size-4" /> Renombrar
                  </button>
                  <button type="button" role="menuitem" disabled={!connected} onClick={() => (setMenu(false), setArchiving(true))} className="flex min-h-11 w-full items-center gap-2.5 rounded-xl px-3 text-left text-sm text-bad hover:bg-bad/10 disabled:opacity-40" data-archive>
                    <Archive className="size-4" /> Archivar
                  </button>
                </div>
              </>
            )}
          </div>
        </div>
      </header>

      {err && <div className="shrink-0 rounded-xl border border-bad/35 bg-bad/8 px-3.5 py-2.5 text-sm text-bad">{err}</div>}

      {approvals[0] && (
        <div className="flex max-h-[62%] min-h-0 shrink-0 flex-col sm:max-h-[58%]">
          <ApprovalCard key={approvals[0].rid} a={approvals[0]} threadName={title} alias={row?.project ?? null} more={approvals.length - 1} onReply={reply} />
        </div>
      )}

      {tab === "msgs" ? (
        <Messages
          msgs={msgs}
          stream={stream?.text ?? null}
          pending={pending}
          canMore={canMore}
          loadingMore={loadingMore}
          loading={loadingMsgs}
          onMore={async () => {
            setLoadingMore(true);
            nRef.current = Math.min(MAX_N, nRef.current + PAGE);
            setN(nRef.current);
            await loadMsgs();
            setLoadingMore(false);
          }}
        />
      ) : (
        <DiffView diff={diff} loading={diffLoading} />
      )}

      <Composer running={running} waiting={waiting} since={since} disabled={disabled} onSend={send} onInterrupt={interrupt} />

      <RenameSheet
        open={renaming}
        current={row?.name ?? ""}
        onClose={() => setRenaming(false)}
        onSave={async (name) => {
          try {
            await cx.rename(id, name);
            live.patchThread(id, { name });
            toast("Nombre cambiado");
            setRenaming(false);
            loadDetail();
          } catch (e) {
            toast(errText(e), true);
          }
        }}
      />
      <Sheet
        open={archiving}
        onClose={() => setArchiving(false)}
        title="¿Archivar este hilo?"
        description="Desaparece de la lista aquí y en la app de la PC. No se borra: la app lo conserva en sus archivados."
        footer={
          <>
            <Button size="lg" onClick={() => setArchiving(false)}>
              Cancelar
            </Button>
            <Button
              size="lg"
              variant="destructive"
              data-confirm-archive
              onClick={async () => {
                try {
                  await cx.archive(id);
                  setArchiving(false);
                  live.dropThread(id);
                  toast("Hilo archivado");
                  onGone();
                } catch (e) {
                  toast(errText(e), true);
                }
              }}
            >
              <Archive /> Archivar
            </Button>
          </>
        }
      >
        <p className="text-sm">
          «{title}»{running && <span className="text-warn"> — tiene un turno en curso; archivarlo no lo detiene.</span>}
        </p>
      </Sheet>
    </div>
  );
}

function RenameSheet({ open, current, onClose, onSave }: { open: boolean; current: string; onClose: () => void; onSave: (n: string) => Promise<void> }) {
  const [v, setV] = useState(current);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    if (open) setV(current);
  }, [open, current]);
  const save = async () => {
    if (!v.trim()) return;
    setBusy(true);
    await onSave(v.trim());
    setBusy(false);
  };
  return (
    <Sheet
      open={open}
      onClose={onClose}
      title="Renombrar hilo"
      description="El nombre cambia también en la app de la PC."
      footer={
        <>
          <Button size="lg" onClick={onClose}>
            Cancelar
          </Button>
          <Button size="lg" variant="primary" disabled={busy || !v.trim() || v.trim() === current} onClick={save} data-save-name>
            {busy ? <Loader2 className="animate-spin" /> : <Pencil />} Guardar
          </Button>
        </>
      }
    >
      <input
        autoFocus
        value={v}
        maxLength={120}
        onChange={(e) => setV(e.target.value)}
        onKeyDown={(e) => e.key === "Enter" && save()}
        className="h-12 w-full rounded-xl border border-line bg-surface-2 px-3.5 text-[15px] outline-none focus:border-accent"
        aria-label="Nombre del hilo"
      />
    </Sheet>
  );
}
