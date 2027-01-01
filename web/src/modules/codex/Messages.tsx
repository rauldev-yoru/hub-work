import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { Brain, ChevronRight, FilePen, ListTodo, Loader2, Plug, SquareTerminal, Wrench } from "lucide-react";
import { cn } from "../../lib/cn";
import { Markdown } from "../../ui/Markdown";
import type { CxMsg } from "./api";
import { baseName, dur } from "./util";

export interface PendingPrompt {
  key: number;
  text: string;
  steer: boolean;
}

/** Text with `inline code` spans (agent / user bubbles). */
function Rich({ text }: { text: string }) {
  const parts = text.split(/(`[^`\n]+`)/g);
  return (
    <>
      {parts.map((p, i) =>
        p.startsWith("`") && p.endsWith("`") && p.length > 2 ? (
          <code key={i} className="rounded bg-surface-3 px-1 py-px font-mono text-[0.92em]">
            {p.slice(1, -1)}
          </code>
        ) : (
          <span key={i}>{p}</span>
        ),
      )}
    </>
  );
}

function Fold({ head, children }: { head: React.ReactNode; children?: React.ReactNode }) {
  const [open, setOpen] = useState(false);
  if (!children) return <div className="flex min-h-9 items-start gap-2.5 px-1 py-1.5 text-[13.5px] text-muted">{head}</div>;
  return (
    <div className="px-1">
      <button type="button" aria-expanded={open} onClick={() => setOpen(!open)} className="flex min-h-11 w-full items-start gap-2.5 py-2.5 text-left text-[13.5px] text-muted hover:text-ink">
        {head}
        <ChevronRight className={cn("mt-0.5 ml-auto size-4 shrink-0 transition-transform", open && "rotate-90")} />
      </button>
      {open && <div className="mb-2 ml-7">{children}</div>}
    </div>
  );
}

const STATUS: Record<string, string> = { completed: "turno completado", interrupted: "turno interrumpido", failed: "turno fallido", inProgress: "turno en curso" };

function Item({ m }: { m: CxMsg }) {
  switch (m.type) {
    case "user": {
      const x = m as Extract<CxMsg, { type: "user" }>;
      return (
        <div className="ml-auto max-w-[88%] rounded-2xl rounded-br-md bg-accent/14 px-3.5 py-2.5 text-[15px]">
          <div className="mb-0.5 text-xs text-muted">Tú</div>
          <div className="break-words whitespace-pre-wrap">
            <Rich text={x.text} />
          </div>
        </div>
      );
    }
    case "agent": {
      const x = m as Extract<CxMsg, { type: "agent" }>;
      return (
        <div className="mr-auto max-w-[92%] min-w-0 rounded-2xl rounded-bl-md bg-surface-2 px-3.5 py-2.5 text-[15px]">
          <div className="mb-0.5 text-xs text-muted">Codex</div>
          <Markdown text={x.text} />
        </div>
      );
    }
    case "reasoning": {
      const x = m as Extract<CxMsg, { type: "reasoning" }>;
      const first = x.summary.split("\n").find((l) => l.trim()) ?? "";
      return (
        <Fold
          head={
            <>
              <Brain className="mt-0.5 size-4 shrink-0" />
              <span className="min-w-0 truncate">
                <b className="font-semibold text-ink">Razonamiento</b>
                {first && ` · ${first.replace(/\*\*/g, "")}`}
              </span>
            </>
          }
        >
          {x.summary.includes("\n") ? <div className="text-[13.5px] whitespace-pre-wrap text-muted">{x.summary.replace(/\*\*/g, "")}</div> : undefined}
        </Fold>
      );
    }
    case "plan": {
      const x = m as Extract<CxMsg, { type: "plan" }>;
      return (
        <Fold
          head={
            <>
              <ListTodo className="mt-0.5 size-4 shrink-0" />
              <b className="font-semibold text-ink">Plan</b>
            </>
          }
        >
          <div className="text-[13.5px] whitespace-pre-wrap">{x.text}</div>
        </Fold>
      );
    }
    case "command": {
      const x = m as Extract<CxMsg, { type: "command" }>;
      const ok = x.exit_code === 0;
      return (
        <Fold
          head={
            <>
              <SquareTerminal className="mt-0.5 size-4 shrink-0" />
              <span className="min-w-0 break-all">
                <span className="font-mono text-[13px] text-ink">{x.command}</span>
                {x.exit_code != null && <span className={ok ? "text-ok" : "text-bad"}> · exit {x.exit_code}</span>}
                {x.status === "inProgress" && <span className="text-accent-soft"> · corriendo</span>}
                {x.status === "declined" && <span className="text-warn"> · rechazado</span>}
                {x.duration_ms != null && ` · ${(x.duration_ms / 1000).toLocaleString("es-PE", { maximumFractionDigits: 1 })} s`}
              </span>
            </>
          }
        >
          {x.output ? <pre className="max-h-72 overflow-auto rounded-xl border border-line bg-bg/70 p-3 font-mono text-xs leading-5 whitespace-pre-wrap">{x.output}</pre> : undefined}
        </Fold>
      );
    }
    case "file_change": {
      const x = m as Extract<CxMsg, { type: "file_change" }>;
      return (
        <Fold
          head={
            <>
              <FilePen className="mt-0.5 size-4 shrink-0" />
              <span className="min-w-0 break-words">
                {x.status === "declined" ? "No cambió" : "Cambió"}{" "}
                {x.files.map((f, i) => (
                  <span key={i}>
                    {i > 0 && ", "}
                    <span className="font-mono text-[13px] text-ink">{baseName(f.path)}</span>
                    {f.kind === "add" && " (nuevo)"}
                    {f.kind === "delete" && " (borrado)"}
                  </span>
                ))}
              </span>
            </>
          }
        />
      );
    }
    case "mcp_tool":
    case "tool": {
      const x = m as Extract<CxMsg, { type: "mcp_tool" }>;
      return (
        <Fold
          head={
            <>
              {m.type === "mcp_tool" ? <Plug className="mt-0.5 size-4 shrink-0" /> : <Wrench className="mt-0.5 size-4 shrink-0" />}
              <span className="min-w-0 break-all">
                <span className="rounded-full border border-info/35 bg-info/10 px-2 py-0.5 font-mono text-xs text-info">
                  {x.server ? `${x.server} · ` : ""}
                  {x.tool}
                </span>
                {x.status === "failed" && <span className="text-bad"> · falló{x.error ? `: ${x.error}` : ""}</span>}
              </span>
            </>
          }
        />
      );
    }
    case "turn": {
      const x = m as Extract<CxMsg, { type: "turn" }>;
      if (x.status === "inProgress") return null;
      const d = x.started_at && x.completed_at ? ` · ${dur(x.completed_at - x.started_at)}` : "";
      return (
        <div className="flex items-center gap-3 py-1 text-xs text-muted" data-turn-sep>
          <span className="h-px flex-1 bg-line" />
          <span className={cn(x.status === "failed" && "text-bad", x.status === "interrupted" && "text-warn")}>
            {STATUS[x.status] ?? x.status}
            {d}
            {x.error && ` · ${x.error}`}
          </span>
          <span className="h-px flex-1 bg-line" />
        </div>
      );
    }
    default:
      return null;
  }
}

/**
 * Message history, OLDEST FIRST, in its own scroll box (never the page): it
 * follows the bottom only while the user is already there; "Cargar anteriores"
 * keeps the reading position.
 */
export function Messages({
  msgs,
  stream,
  pending,
  canMore,
  loadingMore,
  onMore,
  loading,
}: {
  msgs: CxMsg[];
  /** live agent text of the running turn (SSE deltas) */
  stream: string | null;
  pending: PendingPrompt[];
  canMore: boolean;
  loadingMore: boolean;
  onMore: () => void;
  loading: boolean;
}) {
  const box = useRef<HTMLDivElement>(null);
  const stick = useRef(true);
  const anchor = useRef<number | null>(null);
  useLayoutEffect(() => {
    const b = box.current;
    if (!b) return;
    if (anchor.current != null) {
      // older messages prepended: keep the distance from the bottom
      b.scrollTop = b.scrollHeight - anchor.current;
      anchor.current = null;
    } else if (stick.current) b.scrollTop = b.scrollHeight;
  }, [msgs, stream, pending.length]);
  // the box or its content changes size (approval card above opens/closes, fonts,
  // expanded items): stay at the bottom when the user was there
  useEffect(() => {
    const b = box.current;
    if (!b || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(() => {
      if (stick.current && anchor.current == null) b.scrollTop = b.scrollHeight;
    });
    ro.observe(b);
    if (b.firstElementChild) ro.observe(b.firstElementChild);
    return () => ro.disconnect();
  }, []);
  return (
    <div
      ref={box}
      data-messages
      onScroll={(e) => {
        const b = e.currentTarget;
        stick.current = b.scrollHeight - b.scrollTop - b.clientHeight < 48;
      }}
      className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-1"
    >
      <div className="flex min-h-full flex-col justify-end gap-2 py-2">
        {canMore && (
          <button
            type="button"
            disabled={loadingMore}
            onClick={() => {
              const b = box.current;
              if (b) anchor.current = b.scrollHeight - b.scrollTop;
              onMore();
            }}
            className="mx-auto mb-1 min-h-11 rounded-full px-4 text-[13px] font-medium text-muted hover:bg-surface-2 hover:text-ink"
          >
            {loadingMore ? <Loader2 className="inline size-4 animate-spin" /> : "Cargar anteriores"}
          </button>
        )}
        {loading && !msgs.length && <Loader2 className="mx-auto my-8 size-5 animate-spin text-muted" />}
        {!loading && !msgs.length && !pending.length && !stream && <p className="my-8 text-center text-sm text-muted">Sin mensajes todavía.</p>}
        {msgs.map((m, i) => (
          <Item key={`${m.type}:${m.id ?? i}`} m={m} />
        ))}
        {pending.map((p) => (
          <div key={p.key} className="ml-auto max-w-[88%] rounded-2xl rounded-br-md bg-accent/10 px-3.5 py-2.5 text-[15px] opacity-75" data-pending-prompt>
            <div className="mb-0.5 flex items-center gap-1.5 text-xs text-muted">
              <Loader2 className="size-3 animate-spin" /> Tú · {p.steer ? "redirigiendo…" : "enviando…"}
            </div>
            <div className="break-words whitespace-pre-wrap">{p.text}</div>
          </div>
        ))}
        {stream != null && (
          <div className="relative mr-auto max-w-[92%] min-w-0 rounded-2xl rounded-bl-md bg-surface-2 px-3.5 py-2.5 text-[15px]" data-stream>
            <div className="mb-0.5 text-xs text-muted">Codex</div>
            <Markdown text={stream} />
            {/* caret out of the flow (next to the label): nothing reflows when the stream ends */}
            <span className="absolute top-3.5 right-3 h-2 w-3 animate-pulse rounded-sm bg-accent-soft" aria-hidden />
          </div>
        )}
      </div>
    </div>
  );
}
