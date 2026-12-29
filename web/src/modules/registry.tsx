import { lazy, type ComponentType, type LazyExoticComponent } from "react";
import { Activity, Bot, Code2, FolderGit2, Gauge, Library, ListChecks, PenLine, type LucideIcon } from "lucide-react";
import { WorkStatus, SystemStatus, ServicesStatus } from "./tileStatus";
import { ActivityStatus } from "./activity/ActivityIndicator";

/**
 * Module registry: adding a module = one entry here (+ its folder under src/modules/).
 * `component` omitted → the tile renders as "Próximamente" and gets no route/nav item.
 * `status` is an optional live badge for the home tile.
 */
export interface ModuleDef {
  id: string;
  title: string;
  subtitle: string;
  icon: LucideIcon;
  /** Tile glow + icon tint (any CSS color). */
  hue: string;
  component?: LazyExoticComponent<ComponentType>;
  status?: ComponentType;
  /** Full-screen work area (canvas): no page animation, no floating status chips. */
  fullscreen?: boolean;
}

export const MODULES: ModuleDef[] = [
  {
    id: "work",
    title: "Work",
    subtitle: "Worktrees, dev servers y contexto activo",
    icon: FolderGit2,
    hue: "#a78bfa",
    component: lazy(() => import("./work/WorkModule")),
    status: WorkStatus,
  },
  {
    id: "opencode",
    title: "OpenCode",
    subtitle: "Sesiones por worktree, permisos, diff y prompt",
    icon: Code2,
    hue: "#22d3ee",
    component: lazy(() => import("./opencode/OpenCodeModule")),
  },
  {
    id: "pizarra",
    title: "Pizarra",
    subtitle: "Bocetos y capturas anotadas → portapapeles de la PC",
    icon: PenLine,
    hue: "#f472b6",
    component: lazy(() => import("./pizarra/PizarraModule")),
    fullscreen: true,
  },
  {
    id: "actividad",
    title: "Actividad",
    subtitle: "Validaciones, tests y builds en curso, cola y recursos",
    icon: ListChecks,
    hue: "#38bdf8",
    component: lazy(() => import("./activity/ActivityModule")),
    status: ActivityStatus,
  },
  {
    id: "sistema",
    title: "Sistema",
    subtitle: "CPU, RAM, GPU y discos del server",
    icon: Gauge,
    hue: "#60a5fa",
    component: lazy(() => import("./system/SystemModule")),
    status: SystemStatus,
  },
  {
    id: "servicios",
    title: "Servicios",
    subtitle: "Apps del tailnet y contenedores",
    icon: Activity,
    hue: "#34d399",
    component: lazy(() => import("./system/ServicesModule")),
    status: ServicesStatus,
  },
  { id: "agentes", title: "Agentes", subtitle: "Pendientes y tareas de Yoru", icon: Bot, hue: "#f472b6" },
  { id: "media", title: "Media", subtitle: "Biblioteca y descargas", icon: Library, hue: "#fbbf24" },
];

export const LIVE = MODULES.filter((m) => m.component);
