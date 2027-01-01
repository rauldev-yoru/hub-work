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
