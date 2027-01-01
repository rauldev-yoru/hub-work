import { useEffect, useState } from "react";
import { Briefcase, Server, UserRound, type LucideIcon } from "lucide-react";

/**
 * Web sections (docs/architecture.md §7): they only GROUP modules (Home groups,
 * rail/bottom bar of the current section). Module routes stay flat `#/<id>`.
 */
export type SectionId = "trabajo" | "personal" | "sistema";

export interface SectionDef {
  id: SectionId;
  title: string;
  order: number;
  icon: LucideIcon;
}

export const SECTIONS: SectionDef[] = [
  { id: "trabajo", title: "Trabajo", order: 1, icon: Briefcase },
  { id: "personal", title: "Personal", order: 2, icon: UserRound },
  { id: "sistema", title: "Sistema", order: 3, icon: Server },
];

/** "· <text>" after a section title on Home (a module's `summary` renders one). */
export function SectionSummary({ children }: { children: React.ReactNode }) {
  return <span className="truncate text-[13px] text-muted">· {children}</span>;
}

const KEY = "hw.section";
const isSection = (v: unknown): v is SectionId => SECTIONS.some((s) => s.id === v);

/** Last section whose page was open (`localStorage hw.section`). */
export function lastSection(): SectionId | null {
  const v = localStorage.getItem(KEY);
  return isSection(v) ? v : null;
}

/**
 * Section of the nav (rail / bottom bar) for a route:
 * - a module page selects its own section (and remembers it);
 * - a pinned module (Pizarra, D10) keeps the last section, so opening it from
 *   Trabajo doesn't flip the nav to Sistema;
 * - Home: none until a section is tapped.
 * A tap on the switcher overrides it until the route changes (no navigation).
 */
export function useSection(route: string, own: SectionId | null, pinned: boolean) {
  const [pick, setPick] = useState<{ route: string; s: SectionId } | null>(null);
  useEffect(() => {
    if (own && !pinned) localStorage.setItem(KEY, own);
  }, [own, pinned]);
  const base = own ? (pinned ? lastSection() ?? own : own) : null;
  const section = pick && pick.route === route ? pick.s : base;
  const choose = (s: SectionId) => {
    localStorage.setItem(KEY, s);
    setPick({ route, s });
  };
  return { section, choose };
}

/** Amber "pending here" dot of a section button (rendered by a module's `attention`). */
export function AttentionDot({ label }: { label?: string }) {
  return (
    <span
      className="absolute top-1 right-2 size-[9px] rounded-full bg-warn shadow-[0_0_0_2px_var(--color-surface-2)]"
      aria-label={label ?? "pendiente"}
      role="status"
    />
  );
}
