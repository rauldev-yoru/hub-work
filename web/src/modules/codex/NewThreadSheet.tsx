import { useEffect, useState } from "react";
import { Loader2, Play } from "lucide-react";
import { cn, errText } from "../../lib/cn";
import { ErrorBox } from "../../shell/Page";
import { Button } from "../../ui/button";
import { Sheet } from "../../ui/sheet";
import { cx, type CxConfig, type CxPreset } from "./api";
import { effortLabel, modelLabel, SANDBOX } from "./util";

const LAST = "hw.codex.project";

/** Default preset: the one equal to the config defaults, else id `normal`, else the middle one. */
function defaultPreset(c: CxConfig): CxPreset | null {
  const p = c.presets;
  if (!p.length) return null;
  return (
    p.find((x) => x.model === c.defaults.model && x.effort === c.defaults.effort && (c.defaults.model || c.defaults.effort)) ??
    p.find((x) => x.id === "normal") ??
    p[Math.floor((p.length - 1) / 2)]
  );
}

function Choice({ on, onClick, title, sub, testid }: { on: boolean; onClick: () => void; title: React.ReactNode; sub?: React.ReactNode; testid?: string }) {
  return (
    <button
      type="button"
      role="radio"
      aria-checked={on}
      onClick={onClick}
      data-choice={testid}
      className={cn(
        "flex min-h-16 flex-col items-start justify-center rounded-xl border px-3.5 py-2.5 text-left transition-colors",
        on ? "border-accent/70 bg-accent/12" : "border-line bg-surface-2 hover:border-accent/35",
      )}
    >
      <span className="text-[15px] font-medium">{title}</span>
      {sub && <span className="mt-0.5 text-xs text-muted">{sub}</span>}
    </button>
  );
}

/** "Nuevo hilo" (D20): alias, prompt, optional name, preset, sandbox. Creates with wait:false and opens the thread. */
export function NewThreadSheet({ open, onClose, config, onCreated }: { open: boolean; onClose: () => void; config: CxConfig | null; onCreated: (id: string) => void }) {
  const [project, setProject] = useState<string>("");
  const [prompt, setPrompt] = useState("");
  const [name, setName] = useState("");
  const [preset, setPreset] = useState<string | null>(null);
  const [sandbox, setSandbox] = useState("workspace-write");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!open || !config) return;
    const last = localStorage.getItem(LAST);
    setProject((p) => p || (config.projects.some((x) => x.alias === last) ? last! : config.projects[0]?.alias ?? ""));
    setPreset((p) => p ?? defaultPreset(config)?.id ?? null);
    setSandbox((s) => (config.sandboxes.includes(s) ? s : config.defaults.sandbox));
    setError(null);
  }, [open, config]);

  const path = config?.projects.find((p) => p.alias === project)?.path;
  const firstLine = prompt.trim().split("\n")[0]?.slice(0, 48) ?? "";
  const def = config ? defaultPreset(config) : null;

  const create = async () => {
    if (!config || !project || !prompt.trim()) return;
    setBusy(true);
    setError(null);
    const p = config.presets.find((x) => x.id === preset);
    try {
      const r = await cx.create({
        project,
        prompt,
        ...(name.trim() ? { name: name.trim() } : {}),
        ...(p?.model ? { model: p.model } : {}),
        ...(p?.effort ? { effort: p.effort } : {}),
        sandbox,
      });
      localStorage.setItem(LAST, project);
      setPrompt("");
      setName("");
      onCreated(r.thread_id);
    } catch (e) {
      setError(errText(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Sheet
      open={open}
      onClose={onClose}
      size="lg"
      title="Nuevo hilo de Codex"
      description="Se crea en la app de la PC y empieza a trabajar al instante."
      footer={
        <>
          <Button size="lg" onClick={onClose}>
            Cancelar
          </Button>
          <Button size="lg" variant="primary" disabled={busy || !project || !prompt.trim()} onClick={create} data-create>
            {busy ? <Loader2 className="animate-spin" /> : <Play />} Crear hilo
          </Button>
        </>
      }
    >
      {!config ? (
        <Loader2 className="mx-auto my-8 size-5 animate-spin text-muted" />
      ) : (
        <div className="grid gap-5 pb-1" data-new-thread>
          {error && <ErrorBox>{error}</ErrorBox>}
          <div>
            <div className="mb-2 text-[13px] font-semibold text-muted">Proyecto</div>
            {config.projects.length ? (
              <>
                <div className="flex flex-wrap gap-1.5" role="radiogroup" aria-label="Proyecto">
                  {config.projects.map((p) => (
                    <button
                      key={p.alias}
                      type="button"
                      role="radio"
                      aria-checked={project === p.alias}
                      onClick={() => setProject(p.alias)}
                      className={cn(
                        "min-h-11 rounded-xl border px-3.5 text-sm font-medium transition-colors",
                        project === p.alias ? "border-accent/70 bg-accent/12 text-ink" : "border-line bg-surface-2 text-muted hover:text-ink",
                      )}
                    >
                      {p.alias}
                    </button>
                  ))}
                </div>
                {path && <div className="mt-2 font-mono text-[12.5px] break-all text-muted" data-project-path>{path}</div>}
              </>
            ) : (
              <p className="text-sm text-muted">No hay proyectos en la configuración del hub ([codex.projects]).</p>
            )}
          </div>
          <label className="block">
            <div className="mb-2 text-[13px] font-semibold text-muted">Qué tiene que hacer</div>
            <textarea
              value={prompt}
              onChange={(e) => setPrompt(e.target.value)}
              rows={5}
              placeholder="Describe la tarea: qué cambiar, dónde y cómo comprobarlo."
              className="w-full resize-y rounded-xl border border-line bg-surface-2 px-3.5 py-3 text-[15px] outline-none placeholder:text-muted focus:border-accent"
            />
          </label>
          <label className="block">
            <div className="mb-2 text-[13px] font-semibold text-muted">
              Nombre <span className="font-normal">(opcional · por defecto la primera línea)</span>
            </div>
            <input
              value={name}
              onChange={(e) => setName(e.target.value)}
              maxLength={120}
              placeholder={firstLine ? `${firstLine}${prompt.trim().split("\n")[0].length > 48 ? "…" : ""}` : "Nombre del hilo"}
              className="h-12 w-full rounded-xl border border-line bg-surface-2 px-3.5 text-[15px] outline-none placeholder:text-muted focus:border-accent"
            />
          </label>
          {config.presets.length > 0 && (
            <div>
              <div className="mb-2 text-[13px] font-semibold text-muted">Modelo y esfuerzo</div>
              <div className="grid grid-cols-1 gap-2 min-[560px]:grid-cols-3" role="radiogroup" aria-label="Modelo y esfuerzo">
                {config.presets.map((p) => (
                  <Choice
                    key={p.id}
                    testid={`preset-${p.id}`}
                    on={preset === p.id}
                    onClick={() => setPreset(p.id)}
                    title={p.label}
                    sub={[modelLabel(p.model), effortLabel(p.effort)].filter(Boolean).join(" · ") + (p.id === def?.id ? " — por defecto" : "")}
                  />
                ))}
              </div>
            </div>
          )}
          <div>
            <div className="mb-2 text-[13px] font-semibold text-muted">Permisos</div>
            <div className="grid grid-cols-1 gap-2 min-[560px]:grid-cols-2" role="radiogroup" aria-label="Permisos">
              {config.sandboxes.map((s) => (
                <Choice key={s} testid={`sandbox-${s}`} on={sandbox === s} onClick={() => setSandbox(s)} title={SANDBOX[s]?.title ?? s} sub={SANDBOX[s]?.sub} />
              ))}
            </div>
          </div>
        </div>
      )}
    </Sheet>
  );
}
