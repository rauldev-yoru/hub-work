import { useCallback, useEffect, useState } from "react";
import { Laptop, Loader2, Plus, RefreshCw, Server, Sparkles, Trash2 } from "lucide-react";
import { api, type BaseSide, type Listing, type Project, type Side, type WorktreeView } from "../../api";
import { BaseBar, UpdateMainSheet } from "./BaseMain";
import { cn, errText } from "../../lib/cn";
import { Badge } from "../../ui/badge";
import { Button } from "../../ui/button";
import { Card, Empty } from "../../ui/card";
import { Sheet } from "../../ui/sheet";
import { useToast } from "../../ui/toast";
import { ErrorBox, PageHeader, Segmented } from "../../shell/Page";
import { WorktreeCard } from "./WorktreeCard";
import { refreshActivity } from "../activity/useActivity";

export const SIDE_LABEL: Record<Side, string> = { server: "Server", wsl: "WSL (PC)" };
const SideIcon = ({ s }: { s: Side }) => (s === "server" ? <Server /> : <Laptop />);

export default function WorkModule() {
  const toast = useToast();
  const [projects, setProjects] = useState<Project[]>([]);
  const [project, setProject] = useState<string>(() => localStorage.getItem("hw.project") ?? "");
  const [data, setData] = useState<Listing | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [view, setView] = useState<Side | "all">(() => (localStorage.getItem("hw.view") as Side | "all") ?? "all");
  const [logFor, setLogFor] = useState<WorktreeView | null>(null);
  const [creating, setCreating] = useState(false);
  const [confirmRm, setConfirmRm] = useState<{ wt: WorktreeView; preview: string } | null>(null);
  const [diffFor, setDiffFor] = useState<WorktreeView | null>(null);
  const [promoteFor, setPromoteFor] = useState<{ wt: WorktreeView; error: string | null } | null>(null);
  const [base, setBase] = useState<BaseSide[] | null>(null);
  const [mainFor, setMainFor] = useState<BaseSide | null>(null);

  const refresh = useCallback(async () => {
    if (!project) return;
    try {
      setData(await api.list(project));
      setErr(null);
    } catch (e) {
      setErr(errText(e));
    }
  }, [project]);

  useEffect(() => {
    api
      .projects()
      .then((ps) => {
        setProjects(ps);
        setProject((cur) => (ps.find((p) => p.name === cur) ? cur : (ps[0]?.name ?? "")));
      })
      .catch((e) => setErr(errText(e)));
  }, []);

  // Poll faster while a validation/promotion runs. Depend on the derived boolean, never on `data` (fetch loop).
  const anyRunning = !!data?.worktrees.some(
    (w) => w.report?.status === "running" || w.report?.status === "queued" || w.changeset?.promote_status === "running",
  );

  // bases of change sets waiting for promotion → "is it in WSL main yet?"
  const pendingBases = [
    ...new Set((data?.worktrees ?? []).filter((w) => w.changeset && w.changeset.promoted_to == null).map((w) => w.changeset!.base)),
  ].sort().join(",");
  const refreshBase = useCallback(async () => {
    if (!project) return;
    try {
      setBase(await api.baseStatus(project, pendingBases ? pendingBases.split(",") : []));
    } catch {
      /* the strip is optional */
    }
  }, [project, pendingBases]);
  useEffect(() => {
    refreshBase();
    const t = setInterval(() => document.visibilityState === "visible" && refreshBase(), 60000);
    return () => clearInterval(t);
  }, [refreshBase]);
  const wslBase = base?.find((b) => b.side === "wsl");

  useEffect(() => {
    if (!project) return;
    localStorage.setItem("hw.project", project);
    refresh();
    const t = setInterval(() => document.visibilityState === "visible" && refresh(), anyRunning ? 3000 : 8000);
    return () => clearInterval(t);
  }, [project, refresh, anyRunning]);

  useEffect(() => localStorage.setItem("hw.view", view), [view]);

  async function doPromote(w: WorktreeView, atBase: boolean) {
    setBusy(`prom${w.id}`);
    try {
      await api.promote(project, w.id, atBase);
      setPromoteFor(null);
      toast(`Promoviendo #${w.id} a WSL en segundo plano: sigue el progreso en la tarjeta o en Actividad`);
      refreshActivity();
      await refresh();
    } catch (e) {
      setPromoteFor({ wt: w, error: errText(e) });
    } finally {
      setBusy(null);
    }
  }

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
  const sides = proj?.sides ?? [];
  const active = data?.worktrees.find((w) => w.active);
  const externos = data?.worktrees.filter((w) => !w.managed).length ?? 0;
  const shownSides = view === "all" ? sides : sides.filter((s) => s === view);

  return (
    <>
      <PageHeader
        title="Work"
        subtitle="Worktrees por proyecto, en el server y en el PC"
        actions={
          <>
            {projects.length > 1 && (
              <select
                value={project}
                onChange={(e) => setProject(e.target.value)}
                className="h-11 rounded-xl border border-line bg-surface px-3 text-sm"
                aria-label="Proyecto"
              >
                {projects.map((p) => (
                  <option key={p.name} value={p.name}>{p.name}</option>
                ))}
              </select>
            )}
            <Button
              disabled={!!busy || !project}
              onClick={() => run("sync", () => api.sync(project), (r) => `Sync: ${r.adopted.length} externos nuevos`)}
            >
              {busy === "sync" ? <Loader2 className="animate-spin" /> : <RefreshCw />} Sync
            </Button>
            <Button variant="primary" onClick={() => setCreating(true)} disabled={!proj}>
              <Plus /> Nuevo worktree
            </Button>
          </>
        }
      />
      {err && <ErrorBox>{err}</ErrorBox>}
      <BaseBar sides={base} onOpen={setMainFor} />

      {/* active context + capacity */}
      <div className="mb-6 grid gap-3 md:grid-cols-[1fr_auto]">
        <Card className="relative overflow-hidden p-5">
          <div className="pointer-events-none absolute -top-24 -left-10 size-64 rounded-full bg-accent/20 blur-3xl" />
          <div className="relative flex items-center gap-2 text-xs font-medium tracking-wide text-accent-soft uppercase">
            <Sparkles className="size-3.5" /> Contexto activo · lo que ve Yoru
          </div>
          {active ? (
            <div className="relative mt-2">
              <div className="truncate font-mono text-lg sm:text-xl">{active.branch ?? "(detached)"}</div>
              <div className="mt-2 flex flex-wrap items-center gap-2">
                <Badge tone="accent">{project}</Badge>
                <Badge>{SIDE_LABEL[active.side]}</Badge>
                {active.port && <Badge className="font-mono">:{active.port}</Badge>}
                <span className="min-w-0 truncate font-mono text-xs text-muted">{active.path}</span>
              </div>
            </div>
          ) : (
            <div className="relative mt-2 text-sm text-muted">Ninguno. Activa un worktree para que Yoru sepa dónde trabajar.</div>
          )}
        </Card>
        {data && (
          <Card className="flex items-center gap-5 p-5 md:min-w-60">
            <Capacity used={data.managed} max={data.max_worktrees} />
            <div className="text-sm">
              <div className="font-medium">
                {data.managed} de {data.max_worktrees} gestionados
              </div>
              <div className="mt-0.5 text-muted" title="Creados fuera del hub: se listan pero no cuentan para el tope">
                {externos} externos (no cuentan)
              </div>
            </div>
          </Card>
        )}
      </div>

      {sides.length > 1 && (
        <div className="mb-5">
          <Segmented
            value={view}
            onChange={setView}
            options={[
              { value: "all", label: "Todos" },
              ...sides.map((s) => ({
                value: s,
                label: (
                  <>
                    <SideIcon s={s} /> {SIDE_LABEL[s]}
                    <span className="text-muted tabular-nums">{data?.worktrees.filter((w) => w.side === s).length ?? ""}</span>
                  </>
                ),
              })),
            ]}
          />
        </div>
      )}

      {shownSides.map((side) => {
        const items = data?.worktrees.filter((w) => w.side === side) ?? [];
        const offline = data?.offline.includes(side);
        return (
          <section key={side} className="mb-8">
            <div className="mb-3 flex items-center gap-2.5 text-muted [&_svg]:size-[18px]">
              <SideIcon s={side} />
              <h2 className="text-[15px] font-semibold text-ink">{SIDE_LABEL[side]}</h2>
              <span className="text-sm tabular-nums">{items.length}</span>
              {offline && <Badge tone="warn" dot>offline</Badge>}
            </div>
            {items.length === 0 ? (
              <Empty>{offline ? "El PC no responde: la lista volverá cuando despierte." : "Sin worktrees en este lado."}</Empty>
            ) : (
              <div className="grid gap-3 xl:grid-cols-2">
                {items.map((w) => (
                  <WorktreeCard
                    key={w.id}
                    w={w}
                    busy={busy}
                    wslOnline={!data?.offline.includes("wsl")}
                    baseReady={w.changeset ? wslBase?.contains[w.changeset.base] : undefined}
                    a={{
                      onUse: () => run(`use${w.id}`, () => api.use(project, w.id), () => `Activo: ${w.branch ?? w.path}`),
                      onAdopt: () => run(`adopt${w.id}`, () => api.adopt(project, w.id), () => `#${w.id} ahora gestionado (cuenta para el tope)`),
                      onDev: () => run(`dev${w.id}`, () => (w.dev_running ? api.devStop(project, w.id) : api.devStart(project, w.id))),
                      onOpenPc: () => run(`pc${w.id}`, () => api.openPc(project, w.id)),
                      onUpdate: () => run(`upd${w.id}`, () => api.update(project, w.id)),
                      onValidate: () =>
                        run(`val${w.id}`, () => api.validate(project, w.id).finally(refreshActivity), (x) => x.status === "queued" ? `#${w.id} en cola (posición ${x.queue_position}): límite de trabajos pesados` : `Validando #${w.id} (reporte ${x.report_id})`),
                      onLog: () => setLogFor(w),
                      onDiff: () => setDiffFor(w),
                      onPromote: () =>
                        setPromoteFor({ wt: w, error: w.changeset?.promote_status === "fail" ? (w.changeset.promote_message ?? null) : null }),
                      onRm: async () => {
                        setBusy(`rm${w.id}`);
                        try {
                          const r = await api.rm(project, w.id, false);
                          setConfirmRm({ wt: w, preview: r.message });
                        } catch (e) {
                          toast(errText(e), true);
                        } finally {
                          setBusy(null);
                        }
                      },
                    }}
                  />
                ))}
              </div>
            )}
          </section>
        );
      })}

      {proj && (
        <NewSheet
          open={creating}
          sides={proj.sides}
          busy={busy === "new"}
          onClose={() => setCreating(false)}
          onCreate={(branch, side) =>
            run("new", () => api.create(project, branch, side), (r) =>
              r.warnings.length ? `Creado con avisos: ${r.warnings.join(" · ")}` : `Worktree creado: ${branch}`,
            ).then(() => setCreating(false))
          }
        />
      )}

      <UpdateMainSheet
        project={project}
        side={mainFor}
        onClose={() => setMainFor(null)}
        onDone={(u) => {
          toast(u.message ?? "main actualizado");
          refreshBase();
          refresh();
        }}
      />
      <LogSheet project={project} wt={logFor} onClose={() => setLogFor(null)} />
      <DiffSheet wt={diffFor} onClose={() => setDiffFor(null)} />

      <Sheet
        open={!!promoteFor}
        onClose={() => setPromoteFor(null)}
        title={promoteFor ? `Promover a WSL · #${promoteFor.wt.id}` : ""}
        description="Crea la misma rama en un worktree nuevo de WSL (~/Yape/wt) con el cambio SIN commitear. No hace fetch ni push: tú revisas, commiteas firmado y haces push."
        footer={
          promoteFor && (
            <>
              <Button onClick={() => setPromoteFor(null)}>Cancelar</Button>
              {promoteFor.error?.includes("--at-base") && (
                <Button onClick={() => doPromote(promoteFor.wt, true)} disabled={!!busy}>
                  Sobre la base exacta
                </Button>
              )}
              <Button variant="primary" onClick={() => doPromote(promoteFor.wt, false)} disabled={!!busy}>
                {busy === `prom${promoteFor.wt.id}` ? <Loader2 className="animate-spin" /> : null} Promover a WSL
              </Button>
            </>
          )
        }
      >
        {promoteFor?.wt.changeset && (
          <div className="grid gap-3 text-sm">
            <div>
              Rama <span className="font-mono text-accent-soft">{promoteFor.wt.branch}</span> desde <span className="font-mono">main</span> de WSL
              {" "}(debe contener la base <span className="font-mono">{promoteFor.wt.changeset.base.slice(0, 10)}</span>).
            </div>
            <ul className="rounded-xl border border-line bg-bg p-3 font-mono text-xs text-muted">
              {promoteFor.wt.changeset.files.map((f) => <li key={f}>{f}</li>)}
            </ul>
            {promoteFor.error && (
              <div className="rounded-xl border border-bad/40 bg-bad/10 p-3 text-xs whitespace-pre-wrap text-bad">{promoteFor.error}</div>
            )}
          </div>
        )}
      </Sheet>

      <Sheet
        open={!!confirmRm}
        onClose={() => setConfirmRm(null)}
        title={confirmRm ? `Borrar worktree #${confirmRm.wt.id}` : ""}
        description="Esto es lo que pasará (simulación previa):"
        footer={
          <>
            <Button onClick={() => setConfirmRm(null)}>Cancelar</Button>
            <Button
              variant="destructive"
              onClick={() => {
                const id = confirmRm!.wt.id;
                setConfirmRm(null);
                run(`rm${id}`, () => api.rm(project, id, true));
              }}
            >
              <Trash2 /> Borrar worktree
            </Button>
          </>
        }
      >
        {confirmRm && (
          <>
            <pre className="rounded-xl border border-line bg-bg p-3 font-mono text-xs whitespace-pre-wrap text-muted">{confirmRm.preview}</pre>
            <p className="mt-3 text-sm">
              La rama <span className="font-mono text-accent-soft">{confirmRm.wt.branch ?? "(detached)"}</span> se conserva.
            </p>
          </>
        )}
      </Sheet>
    </>
  );
}

function Capacity({ used, max }: { used: number; max: number }) {
  const r = 22, c = 2 * Math.PI * r, pct = Math.min(1, used / Math.max(1, max));
  return (
    <svg viewBox="0 0 56 56" className="size-14 shrink-0 -rotate-90">
      <circle cx="28" cy="28" r={r} fill="none" stroke="var(--color-surface-3)" strokeWidth="6" />
      <circle cx="28" cy="28" r={r} fill="none" stroke={pct >= 1 ? "var(--color-warn)" : "var(--color-accent)"} strokeWidth="6" strokeLinecap="round" strokeDasharray={`${c * pct} ${c}`} />
      <text x="28" y="28" dy="0.35em" textAnchor="middle" className="rotate-90 fill-ink text-[15px] font-semibold" style={{ transformOrigin: "28px 28px" }}>
        {used}
      </text>
    </svg>
  );
}

function NewSheet(props: { open: boolean; sides: Side[]; busy: boolean; onClose: () => void; onCreate: (b: string, s: Side) => void }) {
  const [branch, setBranch] = useState("");
  const [side, setSide] = useState<Side>(props.sides.includes("wsl") ? "wsl" : props.sides[0]);
  const submit = () => {
    if (!branch.trim()) return;
    props.onCreate(branch.trim(), side);
    setBranch("");
  };
  return (
    <Sheet
      open={props.open}
      onClose={props.onClose}
      title="Nuevo worktree"
      description="Usa una rama que ya exista (local u origin/…). En WSL no se hace fetch."
      footer={
        <>
          <Button onClick={props.onClose}>Cancelar</Button>
          <Button variant="primary" onClick={submit} disabled={props.busy || !branch.trim()}>
            {props.busy ? <Loader2 className="animate-spin" /> : <Plus />} Crear worktree
          </Button>
        </>
      }
    >
      <form onSubmit={(e) => { e.preventDefault(); submit(); }} className="grid gap-4">
        <label className="grid gap-2 text-sm">
          <span className="text-muted">Rama</span>
          <input
            autoFocus
            value={branch}
            onChange={(e) => setBranch(e.target.value)}
            placeholder="feature/mi-rama"
            autoCapitalize="off"
            autoCorrect="off"
            spellCheck={false}
            className="h-12 rounded-xl border border-line bg-bg px-4 font-mono text-[15px] outline-none placeholder:text-muted/60 focus:border-accent/70"
          />
        </label>
        <div className="grid gap-2 text-sm">
          <span className="text-muted">Dónde</span>
          <div className="grid grid-cols-2 gap-2">
            {props.sides.map((s) => (
              <button
                type="button"
                key={s}
                onClick={() => setSide(s)}
                className={cn(
                  "flex h-14 items-center gap-3 rounded-xl border px-4 text-left transition-colors [&_svg]:size-5",
                  side === s ? "border-accent/70 bg-accent/12 text-ink" : "border-line text-muted hover:text-ink",
                )}
              >
                <SideIcon s={s} /> {SIDE_LABEL[s]}
              </button>
            ))}
          </div>
        </div>
      </form>
    </Sheet>
  );
}

function LogSheet({ project, wt, onClose }: { project: string; wt: WorktreeView | null; onClose: () => void }) {
  const [log, setLog] = useState("cargando…");
  useEffect(() => {
    if (!wt) return;
    let alive = true;
    setLog("cargando…");
    const tick = () =>
      api
        .devLog(project, wt.id)
        // eslint-disable-next-line no-control-regex
        .then((r) => alive && setLog(r.log.replace(/\x1b\[[0-9;?]*[A-Za-z]/g, "") || "(sin log)"))
        .catch((e) => alive && setLog(errText(e)));
    tick();
    const t = setInterval(tick, 3000);
    return () => {
      alive = false;
      clearInterval(t);
    };
  }, [project, wt]);
  return (
    <Sheet
      open={!!wt}
      onClose={onClose}
      size="xl"
      title={<span className="font-mono">{wt?.branch ?? wt?.path}</span>}
      description={
        <span className="inline-flex items-center gap-2">
          <span className={cn("size-2 rounded-full", wt?.dev_running ? "animate-pulse bg-ok" : "bg-muted")} />
          Logs del servidor de desarrollo · se actualiza cada 3 s
        </span>
      }
    >
      <pre
        ref={(el) => { if (el) el.scrollTop = el.scrollHeight; }}
        className="h-[60dvh] overflow-auto rounded-xl border border-line bg-bg p-4 font-mono text-xs leading-relaxed whitespace-pre-wrap text-muted"
      >
        {log}
      </pre>
    </Sheet>
  );
}

function DiffSheet({ wt, onClose }: { wt: WorktreeView | null; onClose: () => void }) {
  const [diff, setDiff] = useState("cargando…");
  const id = wt?.changeset?.id;
  useEffect(() => {
    if (id == null) return;
    let alive = true;
    setDiff("cargando…");
    api
      .diff(id)
      .then((r) => alive && setDiff(r.diff))
      .catch((e) => alive && setDiff(errText(e)));
    return () => {
      alive = false;
    };
  }, [id]);
  const lines = diff.split("\n");
  const shown = lines.slice(0, 4000);
  const tone = (l: string) =>
    l.startsWith("+++") || l.startsWith("---") || l.startsWith("diff ") || l.startsWith("index ")
      ? "text-ink font-semibold"
      : l.startsWith("@@")
        ? "text-accent-soft"
        : l.startsWith("+")
          ? "text-ok"
          : l.startsWith("-")
            ? "text-bad"
            : "text-muted";
  return (
    <Sheet
      open={!!wt}
      onClose={onClose}
      size="xl"
      title={<span className="font-mono">{wt?.branch ?? wt?.path}</span>}
      description={wt?.changeset ? `Cambio #${wt.changeset.id} · ${wt.changeset.files.length} archivos · +${wt.changeset.insertions} −${wt.changeset.deletions} · base ${wt.changeset.base.slice(0, 10)}` : ""}
    >
      <pre className="h-[60dvh] overflow-auto rounded-xl border border-line bg-bg p-4 font-mono text-xs leading-relaxed">
        {shown.map((l, i) => (
          <div key={i} className={cn("whitespace-pre", tone(l))}>{l || " "}</div>
        ))}
        {lines.length > shown.length && <div className="text-warn">… {lines.length - shown.length} líneas más (usa `hw changeset --diff`)</div>}
      </pre>
    </Sheet>
  );
}
