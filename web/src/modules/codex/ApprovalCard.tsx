import { useEffect, useState } from "react";
import { Check, CheckCheck, ChevronRight, FileMinus, FilePen, FilePlus, FolderClosed, Loader2, Lock, MessageCircleQuestion, ShieldQuestion, SquareTerminal, X, XCircle } from "lucide-react";
import { cn, errText } from "../../lib/cn";
import { Button } from "../../ui/button";
import { Sheet } from "../../ui/sheet";
import { cx, type CxApproval, type CxApprovalFile, type Decision } from "./api";
import { ago, approvalTitle, baseName, canAnswerHere, offers } from "./util";

/** Colored unified patch (no horizontal page overflow: own scroll box). */
export function Patch({ text, className }: { text: string; className?: string }) {
  return (
    <pre className={cn("overflow-auto bg-bg/60 px-3 py-2.5 font-mono text-[12.5px] leading-5", className)}>
      {text.split("\n").map((l, i) => (
        <div
          key={i}
          className={cn(
            "whitespace-pre",
            l.startsWith("+") && !l.startsWith("+++") && "text-ok",
            l.startsWith("-") && !l.startsWith("---") && "text-bad",
            l.startsWith("@@") && "text-info",
            l.startsWith("[contenido oculto") && "text-muted italic",
          )}
        >
          {l || " "}
        </div>
      ))}
    </pre>
  );
}

const KIND_ICON = { add: FilePlus, delete: FileMinus } as Record<string, typeof FilePen>;

/** Approval of the open thread, pinned above the messages (D13/D14). */
export function ApprovalCard({
  a,
  threadName,
  alias,
  more,
  onReply,
}: {
  a: CxApproval;
  threadName: string;
  alias: string | null;
  /** other approvals of the same thread waiting behind this one */
  more: number;
  onReply: (a: CxApproval, d: Decision) => Promise<void>;
}) {
  const [sending, setSending] = useState<Decision | null>(null);
  const [confirm, setConfirm] = useState(false);
  const [files, setFiles] = useState<CxApprovalFile[] | null>(null);
  const [open, setOpen] = useState<Record<string, boolean>>({});
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(t);
  }, []);

  // file changes: full detail (per-file patch) from GET approvals/{rid}
  useEffect(() => {
    if (a.kind !== "file_change") return;
    let alive = true;
    cx.approval(a.rid)
      .then((d) => {
        if (!alive) return;
        setFiles(d.files);
        // the first readable file opens by default (mockup 06)
        const first = d.files.find((f) => !f.redacted);
        if (first) setOpen((o) => (Object.keys(o).length ? o : { [first.path]: true }));
      })
      .catch(() => alive && setFiles(null));
    return () => {
      alive = false;
    };
  }, [a.rid, a.kind]);

  const send = async (d: Decision) => {
    setSending(d);
    try {
      await onReply(a, d);
    } finally {
      setSending(null);
    }
  };

  const answerable = canAnswerHere(a);
  const session = answerable && offers(a, "acceptForSession");
  const Icon = a.kind === "command" ? SquareTerminal : a.kind === "file_change" ? FilePen : a.kind === "permissions" ? ShieldQuestion : MessageCircleQuestion;
  const list: (CxApprovalFile | (CxApproval["file_changes"][number] & { patch?: string }))[] = files ?? a.file_changes;
  const folder = a.cwd ?? a.grant_root;
  return (
    <section data-approval={a.rid} data-kind={a.kind} className="flex min-h-0 shrink flex-col rounded-2xl border border-warn/45 bg-warn/[0.045] shadow-[0_0_0_1px_rgba(251,191,36,0.05)_inset]" aria-label="Aprobación pendiente">
      <header className="flex items-center gap-2.5 px-4 pt-3.5 pb-2 sm:px-5">
        <Icon className="size-5 shrink-0 text-warn" />
        <h3 className="min-w-0 flex-1 text-[15px] font-semibold text-warn sm:text-base">{approvalTitle(a)}</h3>
        {more > 0 && <span className="shrink-0 text-xs text-warn/80">+{more} en cola</span>}
        <span className="shrink-0 rounded-full border border-warn/40 px-2.5 py-0.5 text-xs text-warn tabular-nums">{ago(a.received_at, now)}</span>
      </header>

      {/* detail scrolls inside the card; the answer buttons stay visible */}
      <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-4 sm:px-5">
        {a.kind === "command" && a.command && (
          <div className="mb-3 overflow-x-auto rounded-xl border border-line bg-bg/70 px-3.5 py-3 font-mono text-[14px] break-all whitespace-pre-wrap">
            <span className="text-muted select-none">&gt; </span>
            {a.command}
          </div>
        )}
        <dl className="grid grid-cols-[5.5rem_minmax(0,1fr)] gap-x-3 gap-y-1.5 pb-3 text-sm">
          {folder && (
            <>
              <dt className="text-muted">Carpeta</dt>
              <dd className="font-mono text-[13px] break-all">{folder}</dd>
            </>
          )}
          {a.reason && (
            <>
              <dt className="text-muted">Motivo</dt>
              <dd className="break-words whitespace-pre-wrap">{a.reason}</dd>
            </>
          )}
          <dt className="text-muted">Hilo</dt>
          <dd className="min-w-0 break-words">
            {threadName}
            {alias && (
              <span className="text-muted">
                {" · "}
                <FolderClosed className="inline size-3.5 align-[-2px]" /> <span className="font-mono text-[13px] text-accent-soft">{alias}</span>
              </span>
            )}
          </dd>
        </dl>

        {a.kind === "file_change" && list.length > 0 && (
          <div className="mb-3 overflow-hidden rounded-xl border border-line bg-surface" data-files>
            {list.map((f) => {
              const FI = KIND_ICON[f.kind ?? ""] ?? FilePen;
              const isOpen = !!open[f.path];
              const patch = "patch" in f ? f.patch : undefined;
              return (
                <div key={f.path} className="border-b border-line last:border-b-0">
                  <button
                    type="button"
                    aria-expanded={isOpen}
                    onClick={() => setOpen((o) => ({ ...o, [f.path]: !o[f.path] }))}
                    className="flex min-h-12 w-full items-center gap-2.5 px-3 text-left hover:bg-surface-2"
                  >
                    <FI className="size-[18px] shrink-0 text-muted" />
                    <span className="min-w-0 flex-1 truncate font-mono text-[13px]" title={f.path}>
                      {shortPath(f.path, folder)}
                    </span>
                    {f.kind === "add" && <span className="shrink-0 rounded-full border border-ok/35 bg-ok/10 px-2 py-0.5 text-[11px] text-ok">nuevo</span>}
                    {f.kind === "delete" && <span className="shrink-0 rounded-full border border-bad/35 bg-bad/10 px-2 py-0.5 text-[11px] text-bad">borra</span>}
                    {f.redacted && <Lock className="size-4 shrink-0 text-muted" aria-label="archivo de secretos" />}
                    <span className="shrink-0 font-mono text-[13px] text-ok tabular-nums">+{f.additions}</span>
                    {f.deletions > 0 && <span className="shrink-0 font-mono text-[13px] text-bad tabular-nums">−{f.deletions}</span>}
                    <ChevronRight className={cn("size-4 shrink-0 text-muted transition-transform", isOpen && "rotate-90")} />
                  </button>
                  {isOpen &&
                    (patch != null ? (
                      <Patch text={patch || "(sin contenido)"} className="max-h-80 border-t border-line" />
                    ) : (
                      <div className="border-t border-line px-3 py-2.5 text-xs text-muted">{files === null ? "Cargando el cambio propuesto…" : "Sin detalle."}</div>
                    ))}
                </div>
              );
            })}
          </div>
        )}
        {a.kind === "file_change" && list.length === 0 && <p className="mb-3 text-sm text-muted">La lista de archivos aún no llegó; ábrelo en la PC si no aparece.</p>}
        {a.kind === "permissions" && <p className="mb-3 text-sm text-muted">El detalle del permiso pedido se ve en la app de la PC.</p>}
        {!answerable && <p className="mb-3 text-sm text-muted">Responde en la app de Codex de la PC; desde aquí solo puedes descartarla.</p>}
      </div>

      <footer className="px-4 pt-1 pb-3.5 sm:px-5">
        <div className={cn("grid gap-2", answerable ? (session ? "grid-cols-2 min-[560px]:grid-cols-3 [&>:first-child]:max-[559px]:col-span-2" : "grid-cols-2") : "grid-cols-1")}>
          {answerable && (
            <Button size="lg" variant="success" disabled={!!sending} onClick={() => send("accept")} data-decision="accept">
              {sending === "accept" ? <Loader2 className="animate-spin" /> : <Check />} {sending === "accept" ? "Enviando…" : "Aprobar"}
            </Button>
          )}
          {session && (
            <Button size="lg" variant="default" disabled={!!sending} onClick={() => setConfirm(true)} data-decision="acceptForSession">
              {sending === "acceptForSession" ? <Loader2 className="animate-spin" /> : <CheckCheck />} Para la sesión
            </Button>
          )}
          <Button size="lg" variant="destructive" disabled={!!sending} onClick={() => send("decline")} data-decision="decline">
            {sending === "decline" ? <Loader2 className="animate-spin" /> : <X />} {answerable ? "Rechazar" : "Descartar"}
          </Button>
        </div>
        <div className="mt-2 flex flex-wrap items-center justify-end gap-x-3 gap-y-1 max-sm:mt-1">
          <p className="min-w-0 flex-1 text-xs text-muted max-sm:hidden">{footnote(a, session)}</p>
          {answerable && offers(a, "cancel") && (
            <Button variant="ghost" disabled={!!sending} onClick={() => send("cancel")} className="-mr-2 h-11 px-3 text-[13px]" data-decision="cancel">
              {sending === "cancel" ? <Loader2 className="animate-spin" /> : <XCircle />} Cancelar turno
            </Button>
          )}
        </div>
      </footer>

      <SessionConfirm
        a={a}
        open={confirm}
        onClose={() => setConfirm(false)}
        onConfirm={() => {
          setConfirm(false);
          send("acceptForSession");
        }}
      />
    </section>
  );
}

function footnote(a: CxApproval, session: boolean) {
  const rej = "Rechazar deja que Codex siga sin ejecutarlo; «Cancelar turno» lo detiene.";
  if (!session) return rej;
  if (a.kind === "command") return `«Para la sesión» aprueba este mismo comando durante el resto del hilo (pide confirmación). ${rej}`;
  if (a.kind === "file_change") return "«Para la sesión» deja que Codex escriba en esta carpeta sin volver a preguntar hasta que cierres el hilo.";
  return "«Para la sesión» mantiene este permiso durante el resto del hilo (pide confirmación).";
}

/** Path relative to the approval's folder when inside it. */
function shortPath(p: string, folder: string | null) {
  if (folder) {
    const f = folder.replace(/[\\/]+$/, "").toLowerCase();
    if (p.toLowerCase().startsWith(f + "\\") || p.toLowerCase().startsWith(f + "/")) return p.slice(f.length + 1).replace(/\\/g, "/");
  }
  return p.replace(/\\/g, "/");
}

/** D14: acceptForSession only behind this sheet, saying exactly what it covers. */
export function SessionConfirm({ a, open, onClose, onConfirm }: { a: CxApproval; open: boolean; onClose: () => void; onConfirm: () => void }) {
  const folder = a.cwd ?? a.grant_root;
  return (
    <Sheet
      open={open}
      onClose={onClose}
      title="¿Aprobar para el resto de la sesión?"
      description="Codex no volverá a preguntarte por esto mientras dure el hilo. Para el resto sigue pidiendo aprobación."
      footer={
        <>
          <Button size="lg" onClick={onClose}>
            Cancelar
          </Button>
          <Button size="lg" variant="primary" onClick={onConfirm} data-confirm-session>
            <CheckCheck /> Aprobar para la sesión
          </Button>
        </>
      }
    >
      <div className="grid gap-3 text-sm" data-session-sheet>
        {a.kind === "command" && (
          <>
            <p>Codex podrá ejecutar <b>este mismo comando</b> sin volver a preguntar:</p>
            <div className="rounded-xl border border-line bg-bg/70 px-3.5 py-3 font-mono text-[13px] break-all whitespace-pre-wrap">{a.command}</div>
          </>
        )}
        {a.kind === "file_change" && (
          <p>
            Codex podrá <b>crear y modificar archivos</b> en <span className="font-mono text-[13px] break-all text-accent-soft">{folder ?? "la carpeta del proyecto"}</span> sin volver a preguntar.
          </p>
        )}
        {a.kind === "permissions" && <p>Codex mantendrá <b>el permiso que pidió</b> (ver el detalle en la app de la PC) durante el resto del hilo.</p>}
        <p className="text-muted">Cubre solo este hilo{folder ? ` (${baseName(folder)})` : ""}. Los agentes nunca pueden dar esta aprobación: solo tú desde aquí o desde la app.</p>
      </div>
    </Sheet>
  );
}
