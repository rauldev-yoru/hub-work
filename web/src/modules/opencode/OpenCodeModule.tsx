import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Bot, Check, CheckCheck, FileDiff, Monitor, Play, Plus, RefreshCw, Send, ShieldAlert, Square, X } from "lucide-react";
import { api, useProject, type WorktreeView } from "../work/public";
import { cn, errText } from "../../lib/cn";
import { Badge } from "../../ui/badge";
import { Button } from "../../ui/button";
import { Card, Empty } from "../../ui/card";
import { Markdown } from "../../ui/Markdown";
import { useToast } from "../../ui/toast";
import { ErrorBox, PageHeader } from "../../shell/Page";
import { oc, type Decision, type OcFile, type OcMsg, type OcPerm, type OcSession, type OcStatus, type Sel } from "./api";

/**
 * OpenCode v2, hub-native. Live state is POLLED (3 s while something runs or
 * waits for a permission, 10 s otherwise, paused when the tab is hidden): the
 * hub reaches each side's server with one short curl per request, so there is
 * no long-lived connection to keep alive when the PC sleeps.
 * Deep links (re-read on `hashchange`, the router ignores the query):
 * - `#/opencode?project=yape&sel=27&session=ses_…` opens a worktree and selects
 *   that session (island / overview links: no disk paths in the URL).
 * - `#/opencode?side=server&dir=/abs/path` targets any directory (sandbox/tests).
 */
type HashSel = { project?: string; sel?: string; session?: string; side?: Sel["side"]; dir?: string };

function readHash(): HashSel {
  const q = new URLSearchParams(window.location.hash.split("?")[1] ?? "");
  const g = (k: string) => q.get(k) || undefined;
  return { project: g("project"), sel: g("sel"), session: g("session"), dir: g("dir"), side: (g("side") as Sel["side"]) ?? (g("dir") ? "server" : undefined) };
}

const pickFor = (h: HashSel) => (h.dir ? "dir" : h.sel ? "hash" : "active");

const fmtAgo = (ms: number | null) => {
  if (!ms) return "";
  const s = Math.max(0, (Date.now() - ms) / 1000);
  if (s < 60) return `hace ${Math.round(s)} s`;
  if (s < 3600) return `hace ${Math.round(s / 60)} min`;
  if (s < 86400) return `hace ${Math.round(s / 3600)} h`;
  return `hace ${Math.round(s / 86400)} d`;
};

export default function OpenCodeModule() {
  const { project } = useProject();
  const toast = useToast();
  const [wts, setWts] = useState<WorktreeView[]>([]);
  const [hash, setHash] = useState<HashSel>(readHash);
  const [pick, setPick] = useState<string>(() => pickFor(readHash()));
  const fixed: Sel | null = useMemo(() => (hash.dir ? { dir: hash.dir, side: hash.side ?? "server" } : null), [hash.dir, hash.side]);
  const target: Sel = useMemo(() => {
    if (pick === "dir" && fixed) return fixed;
    if (pick === "hash" && hash.sel) return { project: hash.project, sel: hash.sel };
    if (pick !== "active" && pick !== "dir" && pick !== "hash") return { project, sel: pick };
    return {};
  }, [pick, fixed, hash.project, hash.sel, project]);
  const tkey = JSON.stringify(target);
  // session asked by the link: selected once it shows up in that target's list
  const want = useRef<string | null>(hash.session ?? null);

  const [status, setStatus] = useState<OcStatus | null>(null);
  const [sessions, setSessions] = useState<OcSession[]>([]);
  const [perms, setPerms] = useState<OcPerm[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [sel, setSel] = useState<string | null>(want.current);
  const [loaded, setLoaded] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  // bumped by a link to the SAME target (other session): forces a fresh list so
  // the linked session is found instead of falling back to sessions[0]
  const [nonce, setNonce] = useState(0);

  // the router drops the query: a link that only changes it doesn't remount us
  useEffect(() => {
    const on = () => {
      if (!window.location.hash.startsWith("#/opencode")) return;
      const h = readHash();
      setHash(h);
      setPick(pickFor(h));
      want.current = h.session ?? null;
      if (h.session) setSel(h.session);
      setLoaded(null);
      setNonce((n) => n + 1);
    };
    window.addEventListener("hashchange", on);
    return () => window.removeEventListener("hashchange", on);
  }, []);

  useEffect(() => {
    if (project) api.list(project).then((l) => setWts(l.worktrees.filter((w) => w.managed || w.active))).catch(() => {});
  }, [project]);

  const load = useCallback(async () => {
    try {
      const st = await oc.status(target);
      setStatus(st);
      if (!st.up || !st.target.dir) {
        setSessions([]);
        setPerms([]);
        setLoaded(tkey);
        setError(null);
        return;
      }
      const r = await oc.sessions(target);
      setSessions(r.sessions);
      setPerms(r.permissions);
      setLoaded(tkey);
      setError(null);
    } catch (e) {
      setError(errText(e));
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tkey]);

  const hot = sessions.some((s) => s.status === "busy") || perms.length > 0;
  useEffect(() => {
    load();
    const t = setInterval(() => document.visibilityState === "visible" && load(), hot ? 3000 : 10000);
    return () => clearInterval(t);
  }, [load, hot, nonce]);

  useEffect(() => {
    const w = want.current;
    if (w) {
      if (sessions.some((s) => s.id === w)) {
        want.current = null;
        if (sel !== w) setSel(w);
        return;
      }
      // keep waiting until this target's list is in; then fall back
      if (loaded !== tkey) return;
      want.current = null;
    }
    if (sessions.length && !sessions.some((s) => s.id === sel)) setSel(sessions[0].id);
    if (!sessions.length) setSel(null);
  }, [sessions, sel, loaded, tkey]);

  const run = async (label: string, f: () => Promise<unknown>) => {
    setBusy(true);
    try {
      await f();
      toast(label);
      await load();
    } catch (e) {
      toast(errText(e), true);
    } finally {
      setBusy(false);
    }
  };

  const current = sessions.find((s) => s.id === sel) ?? null;
  return (
    <>
      <PageHeader
        title="OpenCode"
        subtitle={status?.target.dir ? `${status.target.side} · ${status.target.dir}` : "Sesiones de OpenCode v2 por worktree"}
        actions={
          <>
            <label className="flex h-11 items-center gap-2 rounded-xl border border-line bg-surface pr-1 pl-3 text-sm">
              <span className="text-muted">Worktree</span>
              <select value={pick} onChange={(e) => setPick(e.target.value)} className="h-10 max-w-56 bg-transparent font-medium outline-none" aria-label="Worktree">
                <option value="active">Activo</option>
                {fixed && <option value="dir">{fixed.dir?.split("/").slice(-1)[0]} ({fixed.side})</option>}
                {hash.sel && (
                  <option value="hash">
                    #{hash.sel} {wts.find((w) => String(w.id) === hash.sel && (!hash.project || hash.project === project))?.branch ?? hash.project ?? ""} (enlace)
                  </option>
                )}
                {wts.map((w) => (
                  <option key={w.id} value={String(w.id)}>
                    #{w.id} {w.branch ?? w.path} ({w.side})
                  </option>
                ))}
              </select>
            </label>
            {status &&
              (status.up ? (
                <Badge tone="ok" dot>
                  v{status.version}
                </Badge>
              ) : (
                <Badge tone="bad" dot>
                  caído
                </Badge>
              ))}
            {status && !status.up && status.can_start && (
              <Button variant="primary" disabled={busy} onClick={() => run("OpenCode iniciado", () => oc.ensure(target))}>
                <Play /> Iniciar
              </Button>
            )}
            <Button size="icon" onClick={load} aria-label="Actualizar">
              <RefreshCw />
            </Button>
          </>
        }
      />
      {error && <ErrorBox>{error}</ErrorBox>}
      {status && !status.up && <ErrorBox>{status.error ?? "OpenCode no responde"}</ErrorBox>}
      {perms.length > 0 && <Permissions perms={perms} sessions={sessions} busy={busy} onReply={(p, d) => run(d === "reject" ? "Rechazado" : "Permitido", () => oc.reply(target, p.id, p.session, d))} />}
      {status?.up && status.target.dir && (
        <div className="grid grid-cols-1 gap-5 lg:grid-cols-[minmax(0,20rem)_minmax(0,1fr)]">
          <SessionList sessions={sessions} sel={sel} onSel={setSel} busy={busy} onNew={(p) => run("Sesión creada", async () => setSel((await oc.create(target, p)).session.id))} />
          {current ? <SessionPane key={current.id + tkey} t={target} s={current} hot={hot} onAction={run} busy={busy} side={status.target.side} /> : <Empty>Sin sesiones en este worktree. Crea una con un brief.</Empty>}
        </div>
      )}
    </>
  );
}

function Permissions({ perms, sessions, busy, onReply }: { perms: OcPerm[]; sessions: OcSession[]; busy: boolean; onReply: (p: OcPerm, d: Decision) => void }) {
  return (
    <Card className="mb-5 border-warn/40 bg-warn/5 p-4">
      <h2 className="mb-3 flex items-center gap-2 font-semibold text-warn">
        <ShieldAlert className="size-5" /> Permisos pendientes <span className="tabular-nums">{perms.length}</span>
      </h2>
      <div className="grid gap-3">
        {perms.map((p) => (
          <div key={p.id} className="flex flex-col gap-3 rounded-xl border border-line bg-surface p-3 md:flex-row md:items-center">
            <div className="min-w-0 flex-1">
              <div className="font-medium">
                {p.action} <span className="font-mono text-sm text-accent-soft">{p.resources.join(", ")}</span>
              </div>
              <div className="truncate text-xs text-muted">{sessions.find((s) => s.id === p.session)?.title ?? p.session}</div>
            </div>
            <div className="grid grid-cols-3 gap-2 md:flex">
              <Button size="lg" variant="primary" disabled={busy} onClick={() => onReply(p, "once")}>
                <Check /> Permitir una vez
              </Button>
              <Button
                size="lg"
                disabled={busy}
                onClick={() => confirm(`¿Permitir SIEMPRE "${p.action}" para ${p.save.join(", ")}? Queda guardado en OpenCode.`) && onReply(p, "always")}
              >
                <CheckCheck /> Siempre
              </Button>
              <Button size="lg" variant="destructive" disabled={busy} onClick={() => onReply(p, "reject")}>
                <X /> Rechazar
              </Button>
            </div>
          </div>
        ))}
      </div>
    </Card>
  );
}

function SessionList({ sessions, sel, onSel, busy, onNew }: { sessions: OcSession[]; sel: string | null; onSel: (id: string) => void; busy: boolean; onNew: (p: string) => void }) {
  const [open, setOpen] = useState(false);
  const [brief, setBrief] = useState("");
  return (
    <Card className="p-3 self-start">
      <div className="mb-2 flex items-center gap-2 px-1">
        <h2 className="font-semibold">Sesiones</h2>
        <span className="text-sm text-muted tabular-nums">{sessions.length}</span>
        <Button className="ml-auto" onClick={() => setOpen(!open)}>
          <Plus /> Nueva
        </Button>
      </div>
      {open && (
        <div className="mb-3 grid gap-2">
          <textarea value={brief} onChange={(e) => setBrief(e.target.value)} rows={4} placeholder="Brief: QUÉ hacer + contexto (opcional)" className="rounded-xl border border-line bg-surface-2 p-3 text-sm outline-none focus:border-accent" />
          <Button
            variant="primary"
            disabled={busy}
            onClick={() => {
              onNew(brief);
              setBrief("");
              setOpen(false);
            }}
          >
            <Bot /> Crear sesión
          </Button>
        </div>
      )}
      <div className="grid max-h-[60vh] grid-cols-1 gap-1.5 overflow-y-auto">
        {sessions.map((s) => (
          <button
            key={s.id}
            onClick={() => onSel(s.id)}
            className={cn("flex min-h-14 flex-col items-start gap-1 rounded-xl border px-3 py-2 text-left transition-colors", s.id === sel ? "border-accent/60 bg-accent/10" : "border-transparent hover:bg-surface-2")}
          >
            <div className="flex w-full items-center gap-2">
              <span className="min-w-0 flex-1 truncate text-sm font-medium">{s.title ?? s.id}</span>
              {s.pending > 0 && <Badge tone="warn">{s.pending} permiso</Badge>}
              <Badge tone={s.status === "busy" ? "accent" : "neutral"} dot>
                {s.status === "busy" ? "trabajando" : "libre"}
              </Badge>
            </div>
            <div className="text-xs text-muted">
              {fmtAgo(s.updated)}
              {s.outcome && ` · ${s.outcome}`}
              {s.model && ` · ${s.model}`}
            </div>
          </button>
        ))}
      </div>
    </Card>
  );
}

function SessionPane({ t, s, hot, onAction, busy, side }: { t: Sel; s: OcSession; hot: boolean; busy: boolean; side: string; onAction: (label: string, f: () => Promise<unknown>) => Promise<void> }) {
  const [msgs, setMsgs] = useState<OcMsg[]>([]);
  const [text, setText] = useState("");
  const [diff, setDiff] = useState<OcFile[] | null>(null);
  const [scope, setScope] = useState<"session" | "worktree">("session");
  const end = useRef<HTMLDivElement>(null);
  // own scroll box: follow new messages only while the user is at the bottom of THIS pane
  // (never scrollIntoView: at tablet width it scrolled the whole page)
  const stick = useRef(true);
  const load = useCallback(async () => {
    try {
      setMsgs((await oc.session(t, s.id)).messages);
    } catch {
      /* status shown by the parent */
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [s.id, JSON.stringify(t)]);
  const running = s.status === "busy";
  useEffect(() => {
    load();
    const i = setInterval(() => document.visibilityState === "visible" && load(), running || hot ? 3000 : 10000);
    return () => clearInterval(i);
  }, [load, running, hot]);
  useEffect(() => {
    const box = end.current;
    if (box && stick.current) box.scrollTop = box.scrollHeight;
  }, [msgs.length, diff]);
  const showDiff = async (sc: "session" | "worktree") => {
    setScope(sc);
    try {
      setDiff(sc === "session" ? await oc.diff(t, s.id) : (await oc.vcs(t)).files);
    } catch (e) {
      setDiff([]);
      alert(errText(e));
    }
  };
  return (
    <Card className="flex min-w-0 flex-col p-4">
      <div className="mb-3 flex flex-wrap items-center gap-2">
        {/* phones: the title gets its own row, the buttons wrap below */}
        <h2 className="min-w-0 flex-1 truncate font-semibold max-sm:basis-full">{s.title}</h2>
        <Button onClick={() => (diff ? setDiff(null) : showDiff("session"))}>
          <FileDiff /> {diff ? "Mensajes" : "Diff"}
        </Button>
        {running && (
          <Button variant="destructive" disabled={busy} onClick={() => onAction("Interrumpido", () => oc.interrupt(t, s.id))}>
            <Square /> Interrumpir
          </Button>
        )}
        <Button
          disabled={busy || side !== "wsl"}
          title={side !== "wsl" ? "Solo sesiones del lado WSL" : "Abre Windows Terminal en la PC con el TUI en esta sesión"}
          onClick={() => onAction("Abierto en la PC", () => oc.openPc(t, s.id))}
        >
          <Monitor /> OpenCode en PC
        </Button>
      </div>
      {diff ? (
        <div className="grid grid-cols-1 gap-3">
          <div className="flex flex-wrap gap-2">
            <Button variant={scope === "session" ? "primary" : "default"} onClick={() => showDiff("session")}>
              Cambios de la sesión
            </Button>
            <Button variant={scope === "worktree" ? "primary" : "default"} onClick={() => showDiff("worktree")}>
              Worktree (sin commit)
            </Button>
          </div>
          {diff.length === 0 && <Empty>Sin cambios.</Empty>}
          {diff.map((f) => (
            <details key={f.file} open={diff.length < 4} className="rounded-xl border border-line bg-surface-2">
              <summary className="flex cursor-pointer items-center gap-2 px-3 py-2.5 font-mono text-sm">
                <span className="min-w-0 flex-1 truncate">{f.file}</span>
                <span className="text-ok">+{f.additions}</span>
                <span className="text-bad">-{f.deletions}</span>
              </summary>
              {f.patch && (
                <pre className="max-h-96 overflow-auto border-t border-line p-3 text-xs leading-5">
                  {f.patch.split("\n").map((l, i) => (
                    <div key={i} className={cn(l.startsWith("+") && !l.startsWith("+++") && "text-ok", l.startsWith("-") && !l.startsWith("---") && "text-bad", l.startsWith("@@") && "text-info")}>
                      {l || " "}
                    </div>
                  ))}
                </pre>
              )}
            </details>
          ))}
        </div>
      ) : (
        <div
          ref={end}
          onScroll={(e) => {
            const b = e.currentTarget;
            stick.current = b.scrollHeight - b.scrollTop - b.clientHeight < 40;
          }}
          className="grid max-h-[55vh] grid-cols-[minmax(0,1fr)] gap-2 overflow-y-auto overscroll-contain pr-1"
        >
          {msgs.map((m) =>
            m.role === "idle" ? (
              <div key={m.id} className="text-center text-xs text-muted">
                — {m.outcome ?? "listo"} —
              </div>
            ) : (
              <div key={m.id} className={cn("min-w-0 rounded-xl px-3 py-2 text-sm", m.role === "user" ? "ml-8 bg-accent/12" : "mr-8 bg-surface-2")}>
                <div className="mb-0.5 text-xs text-muted">{m.role === "user" ? "Tú / Hermes" : `OpenCode${m.agent ? ` · ${m.agent}` : ""}`}</div>
                {m.text && (m.role === "user" ? <div className="break-words whitespace-pre-wrap">{m.text}</div> : <Markdown text={m.text} />)}
                {m.tools.length > 0 && (
                  <div className="mt-1 flex flex-wrap gap-1">
                    {m.tools.map((x, i) => (
                      <Badge key={i} tone="info">
                        {x}
                      </Badge>
                    ))}
                  </div>
                )}
              </div>
            ),
          )}
          {running && <div className="text-sm text-accent-soft">OpenCode está trabajando…</div>}
        </div>
      )}
      <form
        className="mt-3 flex gap-2"
        onSubmit={(e) => {
          e.preventDefault();
          if (!text.trim()) return;
          const v = text;
          setText("");
          onAction("Enviado", () => oc.prompt(t, s.id, v)).then(load);
        }}
      >
        <textarea
          value={text}
          onChange={(e) => setText(e.target.value)}
          rows={2}
          placeholder="Mensaje para OpenCode"
          className="min-w-0 flex-1 rounded-xl border border-line bg-surface-2 p-3 text-sm outline-none focus:border-accent"
        />
        <Button type="submit" variant="primary" size="lg" className="self-end" disabled={busy || !text.trim()} aria-label="Enviar">
          <Send />
        </Button>
      </form>
    </Card>
  );
}
