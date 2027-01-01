import { useEffect, useRef, useState } from "react";
import { Loader2, Send, ShieldAlert, Square, Zap } from "lucide-react";
import { cn } from "../../lib/cn";
import { Button } from "../../ui/button";
import { dur } from "./util";

function useNarrow() {
  const q = "(max-width: 639px)";
  const [n, setN] = useState(() => window.matchMedia(q).matches);
  useEffect(() => {
    const m = window.matchMedia(q);
    const on = () => setN(m.matches);
    m.addEventListener("change", on);
    return () => m.removeEventListener("change", on);
  }, []);
  return n;
}

/**
 * Turn bar + composer. While a turn runs the composer REDIRECTS it
 * (`steer`, the text joins the running turn); otherwise it starts a turn.
 * The hub always gets `steer:true`, so a turn that started meanwhile never
 * yields a 409 here.
 */
export function Composer({
  running,
  waiting,
  since,
  disabled,
  onSend,
  onInterrupt,
}: {
  running: boolean;
  waiting: boolean;
  /** ms when the running turn started (null = unknown) */
  since: number | null;
  disabled: string | null;
  onSend: (text: string) => Promise<boolean>;
  onInterrupt: () => Promise<void>;
}) {
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [now, setNow] = useState(Date.now());
  const ta = useRef<HTMLTextAreaElement>(null);
  const narrow = useNarrow();
  useEffect(() => {
    if (!running) return;
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(t);
  }, [running]);
  // grow with the text up to ~6 lines
  useEffect(() => {
    const el = ta.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, 168)}px`;
  }, [text]);

  const submit = async () => {
    const v = text.trim();
    if (!v || busy) return;
    setBusy(true);
    setText("");
    const ok = await onSend(v);
    if (!ok) setText(v); // rollback: the text comes back to the box
    setBusy(false);
  };

  return (
    <div className="shrink-0 rounded-2xl border border-line bg-surface p-2.5" data-composer>
      {running && (
        <div
          className={cn(
            "mb-2.5 flex min-h-14 items-center gap-2 rounded-xl sm:gap-3 border px-3 py-1.5 sm:px-3.5",
            waiting ? "border-warn/45 bg-warn/8 text-warn" : "border-accent/40 bg-accent/10 text-accent-soft",
          )}
          data-turnbar
        >
          {waiting ? <ShieldAlert className="size-5 shrink-0" /> : <Loader2 className="size-5 shrink-0 animate-spin" />}
          <span className="min-w-0 flex-1 text-[15px] leading-tight">
            <span className="max-sm:hidden">{waiting ? "Turno en pausa: espera tu aprobación" : "Codex está trabajando"}</span>
            <span className="whitespace-nowrap sm:hidden">{waiting ? "En pausa" : "Trabajando"}</span>
          </span>
          {since && <span className="shrink-0 whitespace-nowrap tabular-nums max-sm:text-sm">{dur((now - since) / 1000)}</span>}
          <Button
            variant="destructive"
            className="max-sm:px-3"
            disabled={stopping}
            onClick={async () => {
              setStopping(true);
              try {
                await onInterrupt();
              } finally {
                setStopping(false);
              }
            }}
            data-interrupt
          >
            {stopping ? <Loader2 className="animate-spin" /> : <Square />} Interrumpir
          </Button>
        </div>
      )}
      <form
        className="flex items-end gap-2.5"
        onSubmit={(e) => {
          e.preventDefault();
          submit();
        }}
      >
        <textarea
          ref={ta}
          value={text}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => {
            // Ctrl/⌘+Enter sends (Enter alone = new line: tablet keyboards)
            if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
              e.preventDefault();
              submit();
            }
          }}
          rows={1}
          disabled={!!disabled}
          placeholder={disabled ?? (running ? (narrow ? "Redirige el turno en curso…" : "Indicación para el turno en curso (se suma sin detenerlo)…") : "Escribe a Codex…")}
          aria-label={running ? "Redirigir el turno" : "Mensaje para Codex"}
          className="min-h-12 min-w-0 flex-1 resize-none sm:min-h-16 rounded-xl border border-line bg-surface-2 px-3.5 py-3 text-[15px] outline-none placeholder:text-muted focus:border-accent disabled:opacity-50"
        />
        <Button type="submit" variant="primary" size="lg" className="h-12 px-4 sm:h-14 sm:px-5" disabled={busy || !!disabled || !text.trim()} aria-label={running ? "Redirigir" : "Enviar"} data-send>
          {busy ? <Loader2 className="animate-spin" /> : running ? <Zap /> : <Send />}
          <span className="max-[480px]:hidden">{running ? "Redirigir" : "Enviar"}</span>
        </Button>
      </form>
    </div>
  );
}
