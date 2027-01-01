import { useEffect, useState } from "react";
import { FolderGit2 } from "lucide-react";
import { api, type Project } from "./api";
import { cn } from "../../lib/cn";

/**
 * Active project shared by every module, persisted in the hub
 * (`/api/active-project`: same value `hw`, the Hermes plugin and the Zellij bar use).
 * One store, polled every 15 s so `hw project use` / an agent's `use` show up here.
 */
type State = { projects: Project[]; project: string; error: string | null };
type L = (s: State) => void;
const listeners = new Set<L>();
let state: State = { projects: [], project: localStorage.getItem("hw.project") ?? "", error: null };
let timer: ReturnType<typeof setInterval> | null = null;

function emit(next: Partial<State>) {
  state = { ...state, ...next };
  if (state.project) localStorage.setItem("hw.project", state.project);
  listeners.forEach((l) => l(state));
}

async function load() {
  try {
    const [ps, f] = await Promise.all([api.projects(), api.activeProject()]);
    const project = f.project && ps.some((p) => p.name === f.project) ? f.project : ps.find((p) => p.name === state.project)?.name ?? ps[0]?.name ?? "";
    emit({ projects: ps, project, error: null });
  } catch (e) {
    emit({ error: e instanceof Error ? e.message : String(e) });
  }
}

export async function setActiveProject(name: string) {
  emit({ project: name });
  try {
    await api.setActiveProject(name);
  } catch (e) {
    emit({ error: e instanceof Error ? e.message : String(e) });
  }
}

export function useProject() {
  const [s, setS] = useState<State>(state);
  useEffect(() => {
    listeners.add(setS);
    if (!timer) {
      load();
      timer = setInterval(() => document.visibilityState === "visible" && load(), 15000);
    }
    return () => {
      listeners.delete(setS);
      if (!listeners.size && timer) {
        clearInterval(timer);
        timer = null;
      }
    };
  }, []);
  return { ...s, setProject: setActiveProject };
}

/** Project picker (hidden with a single project). */
export function ProjectSwitcher({ className }: { className?: string }) {
  const { projects, project, setProject } = useProject();
  if (projects.length < 2) return null;
  return (
    <label className={cn("relative flex h-11 items-center gap-2 rounded-xl border border-line bg-surface pr-1 pl-3 text-sm", className)}>
      <FolderGit2 className="size-4 text-accent-soft" />
      <span className="sr-only">Proyecto</span>
      <select
        value={project}
        onChange={(e) => setProject(e.target.value)}
        className="h-10 min-w-28 appearance-none bg-transparent pr-6 font-medium outline-none"
        aria-label="Proyecto activo"
      >
        {projects.map((p) => (
          <option key={p.name} value={p.name}>
            {p.name}
            {p.server_clone === "readonly" ? " (solo lectura en server)" : ""}
          </option>
        ))}
      </select>
      <span className="pointer-events-none absolute right-3 text-muted">▾</span>
    </label>
  );
}
