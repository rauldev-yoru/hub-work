import { lazy, useEffect, useState, type ComponentType, type LazyExoticComponent } from "react";
import { Activity, Bot, Code2, FolderGit2, Gauge, Library, ListChecks, PenLine, SquareTerminal, type LucideIcon } from "lucide-react";
import type { SectionId } from "../shell/sections";
import { ActivityIndicator, ActivityStatus, ActivitySummary } from "./activity/ActivityIndicator";
import { CodexAttention, CodexChip, CodexStatus, CodexSummary } from "./codex/CodexChip";
import { codexChipActive } from "./codex/overview";
import { ServicesStatus, ServicesSummary, SystemStatus } from "./system/tileStatus";
import { UnlockChip } from "./unlock/Unlock";
import { WorkStatus } from "./work/WorkStatus";

/**
 * Floating chip (top right) declared by a module (docs/architecture.md §7).
 * `section`: only on that module's section pages + Home; `global`: every page.
 */
export interface ChipDef {
  id: string;
  component: ComponentType;
  scope: "section" | "global";
  /** module ids whose page hides the chip (e.g. the activity chip on Actividad) */
  hideOn?: string[];
  /**
   * Chips that render only sometimes (Codex: while an approval waits) declare an
   * external store; the shell drops the chip bar when none of its chips is active,
   * so pages without chips keep their layout.
   */
  active?: ChipActive;
}

export interface ChipActive {
  subscribe: (onChange: () => void) => () => void;
  get: () => boolean;
}

/**
 * Module registry: adding a module = one entry here (+ its folder under src/modules/).
 * `component` omitted → "Próximamente" tile on Home, no route and no nav item.
 */
export interface ModuleDef {
  /** route `#/<id>` (flat; sections only group) */
  id: string;
  section: SectionId;
  title: string;
  subtitle: string;
  icon: LucideIcon;
  /** Tile glow + icon tint (any CSS color). */
  hue: string;
  component?: LazyExoticComponent<ComponentType>;
  /** live badge of the Home tile */
  status?: ComponentType;
  /** Full-screen work area (canvas): no page animation, no floating status chips. */
  fullscreen?: boolean;
  /** hub module id (`GET /api/modules`): hidden when the hub says `configured:false` */
  serverModule?: string;
  chips?: ChipDef[];
  /** pinned at the bottom of EVERY section's nav (D10); its Home tile stays in `section` */
  pinned?: boolean;
  /** placeholder rendered as a compact "Próximamente" tile on Home (D11) */
  compact?: boolean;
  /** one-line summary next to the section title on Home (first module that declares one) */
  summary?: ComponentType;
  /** renders an `AttentionDot` on its section's switcher button while something waits */
  attention?: ComponentType;
}

export const MODULES: ModuleDef[] = [
  // ── Trabajo ──
  {
    id: "work",
    section: "trabajo",
    title: "Work",
    subtitle: "Worktrees, dev servers y contexto activo",
    icon: FolderGit2,
    hue: "#a78bfa",
    component: lazy(() => import("./work/WorkModule")),
    status: WorkStatus,
    serverModule: "work",
    chips: [
      { id: "unlock", component: UnlockChip, scope: "section" },
      { id: "activity", component: ActivityIndicator, scope: "section", hideOn: ["actividad"] },
    ],
  },
  {
    id: "opencode",
    section: "trabajo",
    title: "OpenCode",
    subtitle: "Sesiones por worktree, permisos, diff y prompt",
    icon: Code2,
    hue: "#22d3ee",
    component: lazy(() => import("./opencode/OpenCodeModule")),
    serverModule: "opencode",
  },
  {
    id: "actividad",
    section: "trabajo",
    title: "Actividad",
    subtitle: "Validaciones, tests y builds en curso, cola y recursos",
    icon: ListChecks,
    hue: "#38bdf8",
    component: lazy(() => import("./activity/ActivityModule")),
    status: ActivityStatus,
    serverModule: "work",
    summary: ActivitySummary,
  },
  // ── Personal ──
  {
    id: "codex",
    section: "personal",
    title: "Codex",
    subtitle: "Hilos de la app Codex en la PC, aprobaciones y cupo",
    icon: SquareTerminal,
    hue: "#f59e0b",
    component: lazy(() => import("./codex/CodexModule")),
    status: CodexStatus,
    serverModule: "codex",
    summary: CodexSummary,
    attention: CodexAttention,
    // D12: global, only while an approval is pending (count, no names)
    chips: [{ id: "approvals", component: CodexChip, scope: "global", hideOn: ["codex"], active: codexChipActive }],
  },
  { id: "agentes", section: "personal", title: "Agentes", subtitle: "Pendientes y tareas de Yoru", icon: Bot, hue: "#f472b6", compact: true },
  { id: "media", section: "personal", title: "Media", subtitle: "Biblioteca y descargas", icon: Library, hue: "#fbbf24", compact: true },
  // ── Sistema ──
  {
    id: "sistema",
    section: "sistema",
    title: "Sistema",
    subtitle: "CPU, RAM, GPU y discos del server",
    icon: Gauge,
    hue: "#60a5fa",
    component: lazy(() => import("./system/SystemModule")),
    status: SystemStatus,
    serverModule: "system",
  },
  {
    id: "servicios",
    section: "sistema",
    title: "Servicios",
    subtitle: "Apps del tailnet y contenedores",
    icon: Activity,
    hue: "#34d399",
    component: lazy(() => import("./system/ServicesModule")),
    status: ServicesStatus,
    serverModule: "system",
    summary: ServicesSummary,
  },
  {
    id: "pizarra",
    section: "sistema",
    title: "Pizarra",
    subtitle: "Bocetos y capturas anotadas → portapapeles de la PC",
    icon: PenLine,
    hue: "#f472b6",
    component: lazy(() => import("./pizarra/PizarraModule")),
    fullscreen: true,
    serverModule: "pizarra",
    pinned: true,
  },
];

/** Modules compiled into this web with a page (route lookup, even when hidden). */
export const COMPILED = MODULES.filter((m) => m.component);

// ── visibility: compiled ∩ GET /api/modules `configured` (fail-open) ──

type Configured = Record<string, boolean>;
const KEY = "hw.modules";
const listeners = new Set<(c: Configured | null) => void>();
let configured: Configured | null = (() => {
  try {
    return JSON.parse(localStorage.getItem(KEY) ?? "null");
  } catch {
    return null;
  }
})();
let fetchedAt = 0;

async function refresh() {
  if (Date.now() - fetchedAt < 60_000) return;
  fetchedAt = Date.now();
  try {
    const r = await fetch("/api/modules");
    if (!r.ok) throw new Error(`HTTP ${r.status}`);
    const d = (await r.json()) as { modules?: { id: string; configured: boolean }[] };
    const next: Configured = Object.fromEntries((d.modules ?? []).map((m) => [m.id, m.configured !== false]));
    configured = next;
    localStorage.setItem(KEY, JSON.stringify(next));
  } catch {
    // fail-open: this web is Raul's single UI, an unreachable hub never hides modules
    configured = null;
  }
  listeners.forEach((l) => l(configured));
}

/** Hidden only when the hub lists the module's server module with `configured:false`. */
export function isVisible(m: ModuleDef, c: Configured | null): boolean {
  return !m.serverModule || !c || c[m.serverModule] !== false;
}

/** Registry entries visible on this hub (placeholders included) + the configured map. */
export function useModules() {
  const [c, setC] = useState(configured);
  useEffect(() => {
    listeners.add(setC);
    refresh();
    return () => {
      listeners.delete(setC);
    };
  }, []);
  return { visible: MODULES.filter((m) => isVisible(m, c)), configured: c };
}
