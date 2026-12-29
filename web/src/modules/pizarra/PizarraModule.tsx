import { lazy, Suspense, useCallback, useEffect, useRef, useState } from "react";
import { AppWindow, Eraser, FilePlus2, Loader2, Monitor, MonitorSmartphone, PenLine, RefreshCw, Send, Star } from "lucide-react";
import { cn } from "../../lib/cn";
import { Button } from "../../ui/button";
import { Sheet } from "../../ui/sheet";
import { useToast } from "../../ui/toast";
import { ErrorBox } from "../../shell/Page";
import { formatsText, pc, pcErrorText, type Monitor as Mon, type PizarraConfig, type Screens, type Target } from "./api";
import type { BoardApi, BoardStatus } from "./Board";

/** sticky destination choice */
const TARGET_KEY = "hw.pizarra.target";

// self-hosted Excalidraw fonts (copied into dist/excalidraw/ by vite.config.ts);
// must be set before the Excalidraw chunk loads
(window as unknown as { EXCALIDRAW_ASSET_PATH?: string }).EXCALIDRAW_ASSET_PATH = "/excalidraw/";
const Board = lazy(() => import("./Board"));

type Mode = BoardStatus["mode"];
type Ask = { title: string; text: string; ok: string; run: () => void } | null;

/**
 * Pizarra: sketch on the tablet (S Pen draws, fingers pan/zoom) or annotate a
 * capture of the PC, then "Enviar a PC" = PNG saved in a Windows folder + put on
 * the Windows clipboard as the destination says, to paste into any agent's chat.
 */
export default function PizarraModule() {
  const toast = useToast();
  const [cfg, setCfg] = useState<PizarraConfig | null>(null);
  const [cfgErr, setCfgErr] = useState<string | null>(null);
  const [target, setTarget] = useState<string | null>(null);
  const [status, setStatus] = useState<BoardStatus>({ mode: "blanco", slug: "blanco", empty: true, dirty: false });
  const boardApi = useRef<BoardApi | null>(null);
  const [ready, setReady] = useState(false);
  const [sheet, setSheet] = useState<"monitor" | "ventana" | "destino" | null>(null);
  const [ask, setAsk] = useState<Ask>(null);
  const [sending, setSending] = useState(false);
  const [capturing, setCapturing] = useState<string | null>(null);

  useEffect(() => {
    pc.config()
      .then((c) => {
        setCfg(c);
        if (c.configured) {
          const saved = localStorage.getItem(TARGET_KEY);
          setTarget(c.targets.some((t) => t.id === saved) ? saved : c.default_target);
        }
      })
      .catch((e) => setCfgErr(pcErrorText(e)));
  }, []);

  const configured = cfg?.configured === true;
  const targets: Target[] = cfg?.configured ? cfg.targets : [];
  const current = targets.find((t) => t.id === target) ?? null;

  const onReady = useCallback((a: BoardApi) => {
    boardApi.current = a;
    setReady(true);
  }, []);
  // capture / "Nuevo" store the new scene and remount Board (frees Excalidraw's file cache)
  const [boardKey, setBoardKey] = useState(0);
  const remount = useCallback(() => setBoardKey((k) => k + 1), []);

  /** Run `f` now, or after a confirm when there are unsent strokes (reads the
   * latest status: capture() calls this after awaiting the PC). */
  const statusRef = useRef(status);
  statusRef.current = status;
  const guard = (title: string, ok: string, f: () => void) => {
    if (statusRef.current.dirty) setAsk({ title, text: "Hay trazos sin enviar a la PC. Se perderán.", ok, run: f });
    else f();
  };

  const pickMode = (m: Mode) => {
    if (m === "blanco") {
      if (status.mode === "blanco") return;
      guard("¿Empezar en blanco?", "Descartar y empezar", () => void boardApi.current?.reset());
    } else {
      setSheet(m);
    }
  };

  const capture = async (req: { kind: "monitor"; index: number } | { kind: "window"; hwnd: number }, mode: "monitor" | "ventana") => {
    const key = req.kind === "monitor" ? `m${req.index}` : `w${req.hwnd}`;
    setCapturing(key);
    try {
      const cap = await pc.capture(req);
      setSheet(null);
      guard("¿Reemplazar la pizarra?", "Reemplazar", () => void boardApi.current?.setBackground(cap, mode));
    } catch (e) {
      toast(pcErrorText(e), true);
    } finally {
      setCapturing(null);
    }
  };

  const send = async () => {
    const a = boardApi.current;
    if (!a || !current) return;
    setSending(true);
    try {
      const out = await a.exportPng();
      if (!out) {
        toast("La pizarra está vacía", true);
        return;
      }
      const r = await pc.send(out.blob, current.id, status.slug);
      a.markSent(out.version);
      toast(`Guardado y copiado ✓ ${r.filename}`);
    } catch (e) {
      toast(`${pcErrorText(e)} — la pizarra sigue guardada aquí`, true);
    } finally {
      setSending(false);
    }
  };

  const chooseTarget = (id: string) => {
    setTarget(id);
    localStorage.setItem(TARGET_KEY, id);
    setSheet(null);
  };

  return (
    <>
      {/* full-height work area: right of the side rail (md+), above the bottom bar (narrow) */}
      <div className="fixed inset-x-0 top-0 bottom-[calc(4.25rem+env(safe-area-inset-bottom))] z-30 flex flex-col bg-bg md:bottom-0 md:left-24">
        <div className="flex flex-wrap items-center gap-1.5 border-b border-line bg-surface/90 px-2 py-1.5 backdrop-blur sm:px-3">
          <ModeSwitch value={status.mode} onChange={pickMode} disabled={!ready || !configured} />
          <Button
            size="lg"
            variant="ghost"
            className="px-3"
            onClick={() => guard("¿Nueva pizarra?", "Descartar y empezar", () => void boardApi.current?.reset())}
            disabled={!ready || status.empty}
            aria-label="Nuevo"
            title="Nuevo"
          >
            <FilePlus2 />
            <span className="hidden xl:inline">Nuevo</span>
          </Button>
          <div className="ml-auto flex min-w-0 items-center gap-1.5">
            <button
              onClick={() => setSheet("destino")}
              disabled={!configured}
              className="flex h-12 max-w-[13rem] min-w-0 items-center gap-2 rounded-xl border border-line bg-surface-2 px-3 text-left text-sm transition-colors hover:bg-surface-3 disabled:opacity-40"
              aria-label="Destino"
            >
              <MonitorSmartphone className="size-[18px] shrink-0 text-accent-soft" />
              <span className="min-w-0">
                <span className="block text-[11px] leading-tight text-muted">Destino</span>
                <span className="block truncate font-medium leading-tight">{current?.label ?? "—"}</span>
              </span>
            </button>
            <Button size="lg" variant="primary" className="px-4 text-base" onClick={send} disabled={!ready || !current || status.empty || sending}>
              {sending ? <Loader2 className="animate-spin" /> : <Send />}
              Enviar a PC
            </Button>
          </div>
        </div>

        {(cfgErr || cfg?.configured === false) && (
          <div className="px-3 pt-3 sm:px-4">
            <ErrorBox>{cfgErr ?? "Pizarra no configurada: añade la sección [pizarra] a config.toml del hub (ver examples/config.toml). Puedes dibujar, pero no enviar."}</ErrorBox>
          </div>
        )}

        <div className="relative min-h-0 flex-1">
          <Suspense
            fallback={
              <div className="grid h-full place-items-center text-muted">
                <Loader2 className="size-6 animate-spin" />
              </div>
            }
          >
            <Board key={boardKey} onReady={onReady} onStatus={setStatus} onRemount={remount} />
          </Suspense>
        </div>
      </div>

      {/* sheets outside the z-30 work area so they stack above the nav rail */}
      <MonitorSheet open={sheet === "monitor"} onClose={() => setSheet(null)} capturing={capturing} onPick={(m) => capture({ kind: "monitor", index: m.index }, "monitor")} />
      <WindowSheet open={sheet === "ventana"} onClose={() => setSheet(null)} capturing={capturing} onPick={(hwnd) => capture({ kind: "window", hwnd }, "ventana")} />
      <Sheet
        open={sheet === "destino"}
        onClose={() => setSheet(null)}
        title="Destino"
        description={cfg?.configured ? `Se guarda en ${cfg.save_dir} y se copia al portapapeles de la PC.` : undefined}
      >
        <div className="flex flex-col gap-2 pb-2">
          {targets.map((t) => (
            <button
              key={t.id}
              onClick={() => chooseTarget(t.id)}
              className={cn(
                "flex min-h-14 items-center gap-3 rounded-2xl border px-4 py-3 text-left transition-colors",
                t.id === target ? "border-accent bg-accent/12" : "border-line bg-surface-2 hover:bg-surface-3",
              )}
            >
              <span className="min-w-0 flex-1">
                <span className="block font-medium">{t.label}</span>
                <span className="block text-sm text-muted">Portapapeles: {formatsText(t.clipboard)}</span>
              </span>
              {cfg?.configured && t.id === cfg.default_target && <span className="text-xs text-muted">por defecto</span>}
            </button>
          ))}
        </div>
      </Sheet>
      <Sheet
        open={ask !== null}
        onClose={() => setAsk(null)}
        title={ask?.title}
        description={ask?.text}
        footer={
          <>
            <Button size="lg" onClick={() => setAsk(null)}>
              Cancelar
            </Button>
            <Button
              size="lg"
              variant="destructive"
              onClick={() => {
                ask?.run();
                setAsk(null);
              }}
            >
              <Eraser />
              {ask?.ok}
            </Button>
          </>
        }
      >
        {null}
      </Sheet>
    </>
  );
}

function ModeSwitch({ value, onChange, disabled }: { value: Mode; onChange: (m: Mode) => void; disabled: boolean }) {
  const opts: { v: Mode; label: string; icon: typeof Monitor }[] = [
    { v: "blanco", label: "Blanco", icon: PenLine },
    { v: "monitor", label: "Monitor", icon: Monitor },
    { v: "ventana", label: "Ventana", icon: AppWindow },
  ];
  return (
    <div className="inline-flex rounded-xl border border-line bg-surface p-0.5" role="tablist" aria-label="Modo">
      {opts.map((o) => {
        const Icon = o.icon;
        return (
          <button
            key={o.v}
            role="tab"
            aria-selected={value === o.v}
            disabled={disabled && o.v !== "blanco"}
            onClick={() => onChange(o.v)}
            className={cn(
              "flex h-11 min-w-11 items-center justify-center gap-1.5 rounded-lg px-2.5 text-sm font-medium whitespace-nowrap transition-colors disabled:opacity-40 [&_svg]:size-[18px]",
              value === o.v ? "bg-surface-3 text-ink shadow-sm" : "text-muted hover:text-ink",
            )}
          >
            <Icon />
            {o.label}
          </button>
        );
      })}
    </div>
  );
}

/** Loads /api/pc/screens while `open`. */
function useScreens(open: boolean) {
  const [data, setData] = useState<Screens | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const load = useCallback(() => {
    setLoading(true);
    setErr(null);
    pc.screens()
      .then(setData)
      .catch((e) => setErr(pcErrorText(e)))
      .finally(() => setLoading(false));
  }, []);
  useEffect(() => {
    if (open) load();
  }, [open, load]);
  return { data, err, loading, load };
}

function SheetState({ err, loading, load, empty }: { err: string | null; loading: boolean; load: () => void; empty: boolean }) {
  if (err)
    return (
      <div className="pb-2">
        <ErrorBox>{err}</ErrorBox>
        <Button size="lg" onClick={load}>
          <RefreshCw />
          Reintentar
        </Button>
      </div>
    );
  if (loading && empty)
    return (
      <div className="grid h-40 place-items-center text-muted">
        <Loader2 className="size-6 animate-spin" />
      </div>
    );
  return null;
}

function MonitorSheet({ open, onClose, onPick, capturing }: { open: boolean; onClose: () => void; onPick: (m: Mon) => void; capturing: string | null }) {
  const { data, err, loading, load } = useScreens(open);
  const mons = data?.monitors ?? [];
  const minX = Math.min(...mons.map((m) => m.x));
  const minY = Math.min(...mons.map((m) => m.y));
  const W = Math.max(...mons.map((m) => m.x + m.width)) - minX;
  const H = Math.max(...mons.map((m) => m.y + m.height)) - minY;
  return (
    <Sheet open={open} onClose={onClose} size="xl" title="Capturar monitor" description="Toca un monitor: su captura completa queda de fondo (bloqueada) para anotar encima.">
      <SheetState err={err} loading={loading} load={load} empty={!data} />
      {!err && mons.length > 0 && (
        <div className="mx-auto w-full pb-3" style={{ maxWidth: `min(100%, ${Math.round((50 * W) / H)}vh)` }}>
          <div className="relative w-full" style={{ aspectRatio: `${W} / ${H}` }}>
            {mons.map((m) => {
              const busy = capturing === `m${m.index}`;
              return (
                <button
                  key={m.index}
                  onClick={() => onPick(m)}
                  disabled={capturing !== null}
                  className="absolute p-1"
                  style={{
                    left: `${((m.x - minX) / W) * 100}%`,
                    top: `${((m.y - minY) / H) * 100}%`,
                    width: `${(m.width / W) * 100}%`,
                    height: `${(m.height / H) * 100}%`,
                  }}
                >
                  <span
                    className={cn(
                      "flex h-full min-h-11 w-full flex-col items-center justify-center gap-1 rounded-xl border-2 text-sm transition-colors",
                      m.primary ? "border-accent bg-accent/15" : "border-line bg-surface-2",
                      "hover:bg-surface-3 active:bg-surface-3",
                    )}
                  >
                    {busy ? <Loader2 className="size-5 animate-spin" /> : <Monitor className="size-5" />}
                    <span className="font-semibold">Pantalla {m.index + 1}</span>
                    <span className="text-xs text-muted">
                      {m.width}×{m.height}
                    </span>
                    {m.primary && (
                      <span className="inline-flex items-center gap-1 text-xs text-accent-soft">
                        <Star className="size-3" /> Principal
                      </span>
                    )}
                  </span>
                </button>
              );
            })}
          </div>
        </div>
      )}
    </Sheet>
  );
}

function WindowSheet({ open, onClose, onPick, capturing }: { open: boolean; onClose: () => void; onPick: (hwnd: number) => void; capturing: string | null }) {
  const { data, err, loading, load } = useScreens(open);
  const wins = data?.windows ?? [];
  return (
    <Sheet
      open={open}
      onClose={onClose}
      size="xl"
      title="Capturar ventana"
      description={
        <span className="flex items-center gap-2">
          Funciona aunque esté detrás de otras; las minimizadas no se pueden capturar.
          <Button variant="ghost" size="icon" className="ml-auto" onClick={load} aria-label="Actualizar lista" disabled={loading}>
            <RefreshCw className={cn(loading && "animate-spin")} />
          </Button>
        </span>
      }
    >
      <SheetState err={err} loading={loading} load={load} empty={!data} />
      {!err && data && (
        <div className="flex flex-col gap-2 pb-3">
          {wins.length === 0 && <p className="py-6 text-center text-sm text-muted">No hay ventanas visibles.</p>}
          {wins.map((w) => (
            <button
              key={w.hwnd}
              onClick={() => onPick(w.hwnd)}
              disabled={!w.capturable || capturing !== null}
              className="flex min-h-14 items-center gap-3 rounded-2xl border border-line bg-surface-2 px-4 py-2.5 text-left transition-colors hover:bg-surface-3 disabled:opacity-45"
            >
              {capturing === `w${w.hwnd}` ? <Loader2 className="size-5 shrink-0 animate-spin" /> : <AppWindow className="size-5 shrink-0 text-muted" />}
              <span className="min-w-0 flex-1">
                <span className="block font-medium">{w.process ?? "¿?"}</span>
                <span className="block truncate text-sm text-muted">{w.title || "(sin título)"}</span>
              </span>
              {!w.capturable && <span className="shrink-0 rounded-full bg-surface-3 px-2.5 py-1 text-xs text-muted">Minimizada</span>}
            </button>
          ))}
          {data.hidden > 0 && (
            <p className="pt-1 text-center text-xs text-muted">
              {data.hidden} {data.hidden === 1 ? "ventana protegida oculta" : "ventanas protegidas ocultas"} por la política de privacidad de la PC.
            </p>
          )}
          {data.truncated && (
            <p className="text-center text-xs text-warn">La PC tiene más ventanas de las que caben en la lista (200): se muestran solo las primeras.</p>
          )}
        </div>
      )}
    </Sheet>
  );
}
