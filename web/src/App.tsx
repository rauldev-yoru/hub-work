import { useCallback, useEffect, useState } from "react";
import { clsx } from "clsx";
import {
  Check, Code2, Download, ExternalLink, GitBranch, Laptop, Loader2, Play, Plus, RefreshCw,
  ChevronDown, ChevronRight, ScrollText, Server, ShieldCheck, Square, Star, Trash2, X,
} from "lucide-react";
import { api, type Listing, type Project, type Report, type Side, type WorktreeView } from "./api";

type Toast = { id: number; text: string; bad?: boolean };

const SIDE_LABEL: Record<Side, string> = { server: "Server", wsl: "WSL (PC)" };
const HEALTH_CLS: Record<string, string> = {
  clean: "text-ok border-ok/30",
  dirty: "text-warn border-warn/30",
  missing: "text-bad border-bad/30",
  offline: "text-muted border-line",
};

type BtnProps = React.ButtonHTMLAttributes<HTMLButtonElement> & { tone?: "default" | "accent" | "bad" };

function Btn({ tone = "default", className, ...rest }: BtnProps) {
  return (
    <button
      {...rest}
      className={clsx(
        "inline-flex items-center gap-1.5 rounded-md border px-2.5 py-1.5 text-xs font-medium transition disabled:opacity-40",
        tone === "default" && "border-line bg-surface-2 hover:border-muted/50",
        tone === "accent" && "border-accent/50 bg-accent/15 hover:bg-accent/25",
        tone === "bad" && "border-bad/40 bg-bad/10 text-bad hover:bg-bad/20",
        className,
      )}
    />
  );
}

function Badge({ children, className }: { children: React.ReactNode; className?: string }) {
  return <span className={clsx("rounded border px-1.5 py-0.5 text-[11px] leading-none", className)}>{children}</span>;
}

const errText = (e: unknown) => (e instanceof Error ? e.message : String(e));

export default function App() {
  const [projects, setProjects] = useState<Project[]>([]);
  const [project, setProject] = useState<string>(() => localStorage.getItem("hw.project") ?? "");
  const [data, setData] = useState<Listing | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [toasts, setToasts] = useState<Toast[]>([]);
  const [logFor, setLogFor] = useState<WorktreeView | null>(null);
  const [confirmRm, setConfirmRm] = useState<{ wt: WorktreeView; preview: string } | null>(null);

  const anyRunning = !!data?.worktrees.some((w) => w.report?.status === "running");

  const toast = useCallback((text: string, bad = false) => {
    const id = Date.now() + Math.random();
    setToasts((t) => [...t, { id, text, bad }]);
    setTimeout(() => setToasts((t) => t.filter((x) => x.id !== id)), bad ? 9000 : 4000);
  }, []);

  const refresh = useCallback(async () => {
    if (!project) return;
    try {
      setData(await api.list(project));
    } catch (e) {
      toast(errText(e), true);
    }
  }, [project, toast]);

  useEffect(() => {
    api
      .projects()
      .then((ps) => {
        setProjects(ps);
        setProject((cur) => (ps.find((p) => p.name === cur) ? cur : (ps[0]?.name ?? "")));
      })
      .catch((e) => toast(errText(e), true));
  }, [toast]);

  useEffect(() => {
    if (!project) return;
    localStorage.setItem("hw.project", project);
    refresh();
    const t = setInterval(refresh, anyRunning ? 3000 : 8000);
    return () => clearInterval(t);
  }, [project, refresh, anyRunning]);

  async function run<T>(key: string, fn: () => Promise<T>, ok?: (r: T) => string | undefined) {
    setBusy(key);
    try {
      const r = await fn();
      const m = ok ? ok(r) : (r as { message?: string } | null)?.message;
      if (m) toast(m);
      await refresh();
    } catch (e) {
      toast(errText(e), true);
    } finally {
      setBusy(null);
    }
  }

  const proj = projects.find((p) => p.name === project);
  const active = data?.worktrees.find((w) => w.active);

  return (
    <div className="mx-auto max-w-6xl px-4 py-6 sm:px-6">
      <header className="mb-6 flex flex-wrap items-center gap-3">
        <div className="flex items-center gap-2">
          <GitBranch className="size-5 text-accent" />
          <h1 className="text-lg font-semibold tracking-tight">hub-work</h1>
        </div>
        <select
          value={project}
          onChange={(e) => setProject(e.target.value)}
          className="rounded-md border border-line bg-surface-2 px-2 py-1.5 text-sm"
        >
          {projects.map((p) => (
            <option key={p.name} value={p.name}>{p.name}</option>
          ))}
        </select>
        {data && (
          <span className="text-sm text-muted">
            gestionados <b className="text-ink">{data.managed}</b>/{data.max_worktrees}{" "}<span title="Los externos (creados fuera del hub) no cuentan para el tope">· externos {data.worktrees.filter((w) => !w.managed).length}</span>
          </span>
        )}
        <div className="ml-auto">
          <Btn
            disabled={!!busy}
            onClick={() => run("sync", () => api.sync(project), (r) => `sync: ${r.adopted.length} externos nuevos`)}
          >
            {busy === "sync" ? <Loader2 className="size-3.5 animate-spin" /> : <RefreshCw className="size-3.5" />} Sync
          </Btn>
        </div>
      </header>

      <section className="mb-6 rounded-xl border border-line bg-surface p-4">
        <div className="mb-1 flex items-center gap-2 text-xs uppercase tracking-wider text-muted">
          <Star className="size-3.5" /> Contexto activo (lo que ve Yoru)
        </div>
        {active ? (
          <div className="flex flex-wrap items-baseline gap-x-3 gap-y-1">
            <span className="font-mono text-base">{active.branch ?? "(detached)"}</span>
            <Badge className="border-accent/40 text-accent">{SIDE_LABEL[active.side]}</Badge>
            <span className="font-mono text-xs text-muted">{active.path}</span>
          </div>
        ) : (
          <div className="text-sm text-muted">Ninguno: activa un worktree para que Yoru sepa dónde trabajar.</div>
        )}
      </section>

      {proj && (
        <NewForm
          sides={proj.sides}
          busy={busy === "new"}
          onCreate={(branch, side) =>
            run("new", () => api.create(project, branch, side), (r) =>
              r.warnings.length ? `creado con avisos: ${r.warnings.join(" · ")}` : `worktree creado: ${branch}`,
            )
          }
        />
      )}

      {(proj?.sides ?? []).map((side) => {
        const items = data?.worktrees.filter((w) => w.side === side) ?? [];
        return (
          <section key={side} className="mb-6">
            <h2 className="mb-2 flex items-center gap-2 text-sm font-semibold">
              {side === "server" ? <Server className="size-4" /> : <Laptop className="size-4" />}
              {SIDE_LABEL[side]}
              <span className="font-normal text-muted">({items.length})</span>
              {data?.offline.includes(side) && <Badge className="border-line text-muted">offline</Badge>}
            </h2>
            <div className="grid gap-2">
              {items.length === 0 && (
                <div className="rounded-lg border border-dashed border-line p-4 text-sm text-muted">Sin worktrees.</div>
              )}
              {items.map((w) => (
                <Row
                  key={w.id}
                  w={w}
                  busy={busy}
                  onUse={() => run(`use${w.id}`, () => api.use(project, w.id), () => `activo: ${w.branch ?? w.path}`)}
                  onAdopt={() => run(`adopt${w.id}`, () => api.adopt(project, w.id), () => `#${w.id} ahora gestionado (cuenta para el tope)`)}
                  onDev={() =>
                    run(`dev${w.id}`, () => (w.dev_running ? api.devStop(project, w.id) : api.devStart(project, w.id)))
                  }
                  onUpdate={() => run(`upd${w.id}`, () => api.update(project, w.id))}
                  onValidate={() => run(`val${w.id}`, () => api.validate(project, w.id), (r) => `validando #${w.id} (reporte ${r.report_id})`)}
                  onLog={() => setLogFor(w)}
                  onRm={async () => {
                    try {
                      const r = await api.rm(project, w.id, false);
                      setConfirmRm({ wt: w, preview: r.message });
                    } catch (e) {
                      toast(errText(e), true);
                    }
                  }}
                />
              ))}
            </div>
          </section>
        );
      })}

      {logFor && <LogPanel project={project} wt={logFor} onClose={() => setLogFor(null)} />}

      {confirmRm && (
        <Modal onClose={() => setConfirmRm(null)} title={`Borrar worktree #${confirmRm.wt.id}`}>
          <p className="mb-2 text-sm text-muted">{confirmRm.preview}</p>
          <p className="mb-4 text-sm">
            La rama <span className="font-mono">{confirmRm.wt.branch ?? "(detached)"}</span> se conserva.
          </p>
          <div className="flex justify-end gap-2">
            <Btn onClick={() => setConfirmRm(null)}>Cancelar</Btn>
            <Btn
              tone="bad"
              onClick={() => {
                const id = confirmRm.wt.id;
                setConfirmRm(null);
                run(`rm${id}`, () => api.rm(project, id, true));
              }}
            >
              <Trash2 className="size-3.5" /> Borrar
            </Btn>
          </div>
        </Modal>
      )}

      <div className="fixed bottom-4 right-4 z-50 grid w-80 gap-2">
        {toasts.map((t) => (
          <div
            key={t.id}
            className={clsx(
              "rounded-lg border px-3 py-2 text-sm shadow-lg",
              t.bad ? "border-bad/40 bg-[#1c0d12]" : "border-line bg-surface-2",
            )}
          >
            {t.text}
          </div>
        ))}
      </div>
    </div>
  );
}

function NewForm({ sides, busy, onCreate }: { sides: Side[]; busy: boolean; onCreate: (b: string, s: Side) => void }) {
  const [branch, setBranch] = useState("");
  const [side, setSide] = useState<Side>(sides.includes("wsl") ? "wsl" : sides[0]);
  return (
    <form
      className="mb-6 flex flex-wrap items-center gap-2"
      onSubmit={(e) => {
        e.preventDefault();
        if (!branch.trim()) return;
        onCreate(branch.trim(), side);
        setBranch("");
      }}
    >
      <input
        value={branch}
        onChange={(e) => setBranch(e.target.value)}
        placeholder="rama existente (local u origin/…)"
        className="min-w-64 flex-1 rounded-md border border-line bg-surface-2 px-3 py-1.5 font-mono text-sm outline-none focus:border-accent/60"
      />
      <select
        value={side}
        onChange={(e) => setSide(e.target.value as Side)}
        className="rounded-md border border-line bg-surface-2 px-2 py-1.5 text-sm"
      >
        {sides.map((s) => (
          <option key={s} value={s}>{SIDE_LABEL[s]}</option>
        ))}
      </select>
      <Btn tone="accent" type="submit" disabled={busy || !branch.trim()}>
        {busy ? <Loader2 className="size-3.5 animate-spin" /> : <Plus className="size-3.5" />} Nuevo worktree
      </Btn>
    </form>
  );
}

function Row(props: {
  w: WorktreeView;
  busy: string | null;
  onUse: () => void;
  onAdopt: () => void;
  onDev: () => void;
  onUpdate: () => void;
  onValidate: () => void;
  onLog: () => void;
  onRm: () => void;
}) {
  const { w, busy } = props;
  const spin = (k: string) => (busy === k ? <Loader2 className="size-3.5 animate-spin" /> : null);
  return (
    <div className={clsx("rounded-lg border bg-surface p-3", w.active ? "border-accent/60" : "border-line")}>
      <div className="flex flex-wrap items-center gap-2">
        <span className="font-mono text-sm">{w.branch ?? `(detached) ${w.path.split("/").pop()}`}</span>
        <span className="text-xs text-muted">#{w.id}</span>
        {w.active && <Badge className="border-accent/50 text-accent">activo</Badge>}
        <Badge className={HEALTH_CLS[w.health]}>{w.health}</Badge>
        <Badge className="border-line text-muted" >{w.managed ? w.origin : "externo"}</Badge>
        {!!w.unpushed && <Badge className="border-warn/30 text-warn">{w.unpushed} sin push</Badge>}
        {w.report && <ReportBadge r={w.report} />}
        {w.port && (
          <Badge className={w.dev_running ? "border-ok/40 text-ok" : "border-line text-muted"}>
            :{w.port}
            {w.dev_running ? " ● corriendo" : ""}
          </Badge>
        )}
      </div>
      <div className="mt-1 truncate font-mono text-xs text-muted">
        {w.path}
        {w.head ? ` · ${w.head}` : ""}
      </div>
      <div className="mt-2 flex flex-wrap gap-1.5">
        {!w.active && (
          <Btn onClick={props.onUse} disabled={!!busy}>
            {spin(`use${w.id}`) ?? <Check className="size-3.5" />} Activar
          </Btn>
        )}
        {!w.managed && (
          <Btn onClick={props.onAdopt} disabled={!!busy}>
            {spin(`adopt${w.id}`) ?? <Plus className="size-3.5" />} Gestionar
          </Btn>
        )}
        {w.can_dev && (
          <Btn tone={w.dev_running ? "default" : "accent"} onClick={props.onDev} disabled={!!busy}>
            {spin(`dev${w.id}`) ?? (w.dev_running ? <Square className="size-3.5" /> : <Play className="size-3.5" />)}
            {w.dev_running ? "Parar" : "Levantar"}
          </Btn>
        )}
        {w.can_dev && (
          <Btn onClick={props.onLog}>
            <ScrollText className="size-3.5" /> Logs
          </Btn>
        )}
        {w.dev_running && w.app_url && (
          <a href={w.app_url} target="_blank" rel="noreferrer">
            <Btn>
              <ExternalLink className="size-3.5" /> Abrir app
            </Btn>
          </a>
        )}
        {w.editor_url && (
          <a href={w.editor_url}>
            <Btn>
              <Code2 className="size-3.5" /> VS Code
            </Btn>
          </a>
        )}
        {w.can_update && w.managed && (
          <Btn onClick={props.onUpdate} disabled={!!busy}>
            {spin(`upd${w.id}`) ?? <Download className="size-3.5" />} Actualizar
          </Btn>
        )}
        {w.can_validate && (
          <Btn onClick={props.onValidate} disabled={!!busy || w.report?.status === "running"}>
            {spin(`val${w.id}`) ?? <ShieldCheck className="size-3.5" />} Validar
          </Btn>
        )}
        <Btn className="ml-auto hover:border-bad/50 hover:text-bad" onClick={props.onRm} disabled={!!busy} title="Borrar worktree">
          {spin(`rm${w.id}`) ?? <Trash2 className="size-3.5" />}
        </Btn>
      </div>
      {w.report && <ReportDetail r={w.report} />}
    </div>
  );
}

const REPORT_CLS: Record<Report["status"], string> = {
  ok: "border-ok/40 text-ok",
  fail: "border-bad/40 text-bad",
  running: "border-accent/40 text-accent",
  interrupted: "border-warn/30 text-warn",
};
const REPORT_TXT: Record<Report["status"], string> = {
  ok: "validado ✔",
  fail: "validación ✘",
  running: "validando…",
  interrupted: "validación interrumpida",
};
const secs = (ms: number) => `${(ms / 1000).toFixed(1)}s`;

function ReportBadge({ r }: { r: Report }) {
  return (
    <Badge className={REPORT_CLS[r.status]}>
      {r.status === "running" && <Loader2 className="mr-1 inline size-3 animate-spin" />}
      {REPORT_TXT[r.status]}
    </Badge>
  );
}

function ReportDetail({ r }: { r: Report }) {
  const [open, setOpen] = useState(false);
  const [show, setShow] = useState<string | null>(null);
  const when = new Date((r.finished_at ?? r.started_at) * 1000).toLocaleString();
  return (
    <div className="mt-2 rounded-md border border-line bg-bg/40 px-2 py-1.5 text-xs">
      <button className="flex w-full items-center gap-1.5 text-left text-muted hover:text-ink" onClick={() => setOpen(!open)}>
        {open ? <ChevronDown className="size-3.5" /> : <ChevronRight className="size-3.5" />}
        Reporte #{r.id} · {r.head ?? "?"} · {when} ·{" "}
        {r.checks.map((c) => (
          <span key={c.name} className={c.ok ? "text-ok" : "text-bad"}>
            {c.name} {c.ok ? "✔" : "✘"} {secs(c.duration_ms)}
          </span>
        )).reduce<React.ReactNode[]>((a, x, i) => (i ? [...a, " · ", x] : [x]), [])}
      </button>
      {open && (
        <div className="mt-2 grid gap-1">
          {r.checks.map((c) => (
            <div key={c.name}>
              <button className="flex items-center gap-2 font-mono hover:text-ink" onClick={() => setShow(show === c.name ? null : c.name)}>
                <span className={c.ok ? "text-ok" : "text-bad"}>{c.ok ? "✔" : "✘"}</span>
                <b>{c.name}</b>
                <span className="text-muted">exit {c.code} · {secs(c.duration_ms)} · {c.cmd}</span>
              </button>
              {show === c.name && (
                <pre className="mt-1 max-h-80 overflow-auto whitespace-pre-wrap rounded bg-bg p-2 font-mono text-[11px] leading-relaxed text-muted">
                  {c.tail || "(sin salida)"}
                </pre>
              )}
            </div>
          ))}
          {r.status === "running" && <div className="text-muted">ejecutando el siguiente check…</div>}
        </div>
      )}
    </div>
  );
}

function LogPanel({ project, wt, onClose }: { project: string; wt: WorktreeView; onClose: () => void }) {
  const [log, setLog] = useState("cargando…");
  useEffect(() => {
    let alive = true;
    const tick = () =>
      api
        .devLog(project, wt.id)
        .then((r) => alive && setLog(r.log || "(sin log)"))
        .catch((e) => alive && setLog(errText(e)));
    tick();
    const t = setInterval(tick, 3000);
    return () => {
      alive = false;
      clearInterval(t);
    };
  }, [project, wt.id]);
  return (
    <Modal onClose={onClose} title={`Logs · ${wt.branch ?? wt.path}`} wide>
      <pre className="max-h-[65vh] overflow-auto whitespace-pre-wrap rounded-md bg-bg p-3 font-mono text-[11px] leading-relaxed text-muted">
        {log}
      </pre>
    </Modal>
  );
}

function Modal(props: { title: string; children: React.ReactNode; onClose: () => void; wide?: boolean }) {
  return (
    <div className="fixed inset-0 z-40 grid place-items-center bg-black/60 p-4" onClick={props.onClose}>
      <div
        className={clsx("w-full rounded-xl border border-line bg-surface p-4", props.wide ? "max-w-4xl" : "max-w-md")}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="mb-3 flex items-center">
          <h3 className="text-sm font-semibold">{props.title}</h3>
          <button className="ml-auto text-muted hover:text-ink" onClick={props.onClose}>
            <X className="size-4" />
          </button>
        </div>
        {props.children}
      </div>
    </div>
  );
}
