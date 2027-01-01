import { useCallback, useEffect, useState, useSyncExternalStore } from "react";
import { House, LayoutGrid, type LucideIcon } from "lucide-react";
import { cn } from "../lib/cn";
import { Link, navigate } from "../lib/router";
import { MODULES, useModules, type ChipActive, type ModuleDef } from "../modules/registry";
import { Sheet } from "../ui/sheet";
import { SECTIONS, useSection, type SectionDef, type SectionId } from "./sections";

type Item = { id: string; title: string; icon: LucideIcon };
const HOME: Item = { id: "", title: "Inicio", icon: House };

/** true once the page is scrolled: the top bar turns solid only when content is beneath it. */
function useScrolled() {
  const [s, setS] = useState(() => window.scrollY > 4);
  useEffect(() => {
    const on = () => setS(window.scrollY > 4);
    on();
    window.addEventListener("scroll", on, { passive: true });
    return () => window.removeEventListener("scroll", on);
  }, []);
  return s;
}

/**
 * Shell: side rail (≥ md: tablets landscape/PC — thumb-reachable on the left edge)
 * with the section switcher on top (D9 A), the current section's modules below and
 * pinned modules at the bottom (D10); on narrow screens a bottom bar with the same
 * items + "Secciones" (sheet). Chips top right come from the registry by scope.
 */
export function Layout({ route, children }: { route: string; children: React.ReactNode }) {
  const current = route.split("/")[1] ?? "";
  const { visible } = useModules();
  // the page's module (placeholders too: their page belongs to their section)
  const page = MODULES.find((m) => m.id === current);
  const { section, choose } = useSection(route, page?.section ?? null, !!page?.pinned);
  const fullscreen = !!page?.component && !!page.fullscreen;
  const navigable = visible.filter((m) => m.component);
  const sectionMods = navigable.filter((m) => !m.pinned && m.section === section);
  const items: Item[] = [...(current === "" ? [HOME] : []), ...sectionMods];
  const pinned = navigable.filter((m) => m.pinned);
  const chips = visible.flatMap((m) =>
    (m.chips ?? [])
      .filter((c) => c.scope === "global" || current === "" || m.section === page?.section)
      .filter((c) => !c.hideOn?.includes(current))
      .map((c) => ({ key: `${m.id}.${c.id}`, C: c.component, active: c.active })),
  );
  const anyChip = useChipsActive(chips);
  const [sheet, setSheet] = useState(false);
  const scrolled = useScrolled();
  const bar = !fullscreen && anyChip;
  return (
    // --chrome-top / --chrome-bottom: space the shell takes above / below the page
    // content, for modules that fill the viewport with their own scroll panes (Codex)
    <div
      className={cn(
        "min-h-dvh md:pl-24 [--chrome-bottom:calc(6.5rem+env(safe-area-inset-bottom))] md:[--chrome-bottom:3rem]",
        bar ? "[--chrome-top:4rem] md:[--chrome-top:4.25rem]" : "[--chrome-top:1.5rem] md:[--chrome-top:2.5rem]",
      )}
    >
      {/* Chips live in a sticky top bar that RESERVES its height: content scrolls beneath a
          solid blurred band and is never covered by floating pills (transparent at the top). */}
      {bar && (
        <header
          data-topbar
          className={cn(
            "sticky top-0 z-30 flex min-h-14 items-center justify-end border-b px-3 py-1.5 transition-colors",
            scrolled ? "border-line bg-bg/90 backdrop-blur" : "border-transparent",
          )}
        >
          <div className="flex items-center gap-2" data-chips>
            {chips.map(({ key, C }) => (
              <span key={key} data-chip={key} className="contents">
                <C />
              </span>
            ))}
          </div>
        </header>
      )}
      <nav className="fixed inset-y-0 left-0 z-40 hidden w-24 flex-col items-center gap-2 overflow-y-auto border-r border-line bg-surface/80 py-5 backdrop-blur md:flex" aria-label="Navegación">
        <Link to="/" className="mb-2 grid size-12 shrink-0 place-items-center rounded-2xl bg-accent font-display text-lg font-bold text-white shadow-[0_8px_30px_-8px_var(--color-accent)]" aria-label="Inicio">
          H
        </Link>
        <Switcher section={section} visible={visible} onPick={choose} />
        <span className="my-1 h-px w-12 shrink-0 bg-line" />
        {items.map((it) => (
          <NavItem key={it.id} it={it} on={current === it.id} />
        ))}
        {section && sectionMods.length === 0 && <span className="px-2 pt-1 text-center text-[11px] text-muted">Próximamente</span>}
        <span className="min-h-2 flex-1" />
        {pinned.map((it) => (
          <NavItem key={it.id} it={it} on={current === it.id} />
        ))}
      </nav>

      <main
        className={cn(
          "mx-auto max-w-7xl px-4 pb-[calc(6.5rem+env(safe-area-inset-bottom))] sm:px-6 md:px-8 md:pb-12",
          bar ? "pt-2 md:pt-3" : "pt-6 md:pt-10",
        )}
      >
        {children}
      </main>

      <nav data-bottombar className="fixed inset-x-0 bottom-0 z-40 flex border-t border-line bg-surface/90 px-2 pt-1.5 pb-[max(0.375rem,env(safe-area-inset-bottom))] backdrop-blur md:hidden" aria-label="Navegación">
        {[...items, ...pinned].map((it) => (
          <NavItem key={it.id} it={it} on={current === it.id} bar />
        ))}
        <button type="button" onClick={() => setSheet(true)} className="group flex min-h-14 flex-1 flex-col items-center justify-center gap-1 text-[11px] font-medium text-muted hover:text-ink">
          <span className="relative grid h-8 w-14 place-items-center rounded-full group-hover:bg-surface-2">
            <LayoutGrid className="size-5" />
            <Attention sections={SECTIONS.filter((s) => s.id !== section)} visible={visible} />
          </span>
          Secciones
        </button>
      </nav>
      <SectionsSheet open={sheet} onClose={() => setSheet(false)} visible={visible} current={current} />
    </div>
  );
}

/**
 * true when at least one chip renders: chips without an `active` store always do;
 * the others (Codex, only while an approval waits) report it through their store.
 */
function useChipsActive(chips: { key: string; active?: ChipActive }[]) {
  const live = chips.filter((c) => c.active);
  const sig = live.map((c) => c.key).join(",");
  const subscribe = useCallback(
    (cb: () => void) => {
      const offs = live.map((c) => c.active!.subscribe(cb));
      return () => offs.forEach((off) => off());
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [sig],
  );
  return useSyncExternalStore(subscribe, () => chips.some((c) => !c.active || c.active.get()));
}

/** D9 option A: three stacked section buttons at the top of the rail. */
function Switcher({ section, visible, onPick }: { section: SectionId | null; visible: ModuleDef[]; onPick: (s: SectionId) => void }) {
  return (
    <div className="flex shrink-0 flex-col gap-1 rounded-[18px] border border-line bg-surface-2 p-1" role="tablist" aria-label="Secciones">
      {SECTIONS.map((s) => {
        const on = s.id === section;
        return (
          <button
            key={s.id}
            type="button"
            role="tab"
            aria-selected={on}
            data-section-tab={s.id}
            onClick={() => onPick(s.id)}
            className={cn(
              "relative flex h-[52px] w-16 flex-col items-center justify-center gap-0.5 rounded-[14px] text-[10px] font-semibold transition-colors",
              on ? "bg-surface-3 text-ink shadow-[inset_0_1px_0_rgba(255,255,255,0.04)]" : "text-muted hover:text-ink",
            )}
          >
            <s.icon className={cn("size-[18px]", on && "text-accent-soft")} />
            {s.title}
            {!on && <Attention sections={[s]} visible={visible} />}
          </button>
        );
      })}
    </div>
  );
}

/** Attention dots declared by the visible modules of `sections`. */
function Attention({ sections, visible }: { sections: SectionDef[]; visible: ModuleDef[] }) {
  const ids = new Set(sections.map((s) => s.id));
  return (
    <>
      {visible
        .filter((m) => m.attention && ids.has(m.section))
        .map((m) => {
          const A = m.attention!;
          return <A key={m.id} />;
        })}
    </>
  );
}

/** Narrow screens: every section with its modules (+ Inicio) in a bottom sheet. */
function SectionsSheet({ open, onClose, visible, current }: { open: boolean; onClose: () => void; visible: ModuleDef[]; current: string }) {
  const go = (id: string) => {
    onClose();
    navigate(`/${id}`);
  };
  return (
    <Sheet open={open} onClose={onClose} title="Secciones">
      <div className="flex flex-col gap-4 pb-2">
        <SheetItem it={HOME} on={current === ""} onClick={() => go("")} />
        {SECTIONS.map((s) => {
          const mods = visible.filter((m) => m.section === s.id && m.component);
          return (
            <div key={s.id}>
              <div className="mb-2 flex items-center gap-2 text-[13px] font-semibold tracking-wide text-muted uppercase">
                <s.icon className="size-4 text-accent-soft" />
                {s.title}
                <span className="relative size-[9px]">
                  <Attention sections={[s]} visible={visible} />
                </span>
              </div>
              {mods.length ? (
                <div className="grid grid-cols-2 gap-2">
                  {mods.map((m) => (
                    <SheetItem key={m.id} it={m} on={current === m.id} onClick={() => go(m.id)} />
                  ))}
                </div>
              ) : (
                <div className="text-sm text-muted">Próximamente</div>
              )}
            </div>
          );
        })}
      </div>
    </Sheet>
  );
}

function SheetItem({ it, on, onClick }: { it: Item; on: boolean; onClick: () => void }) {
  const Icon = it.icon;
  return (
    <button
      type="button"
      onClick={onClick}
      aria-current={on ? "page" : undefined}
      className={cn(
        "flex min-h-12 w-full items-center gap-3 rounded-xl border px-3.5 text-left text-sm font-medium transition-colors",
        on ? "border-accent/40 bg-accent/15 text-ink" : "border-line bg-surface-2 text-muted hover:text-ink",
      )}
    >
      <Icon className={cn("size-5", on && "text-accent-soft")} />
      {it.title}
    </button>
  );
}

function NavItem({ it, on, bar }: { it: Item; on: boolean; bar?: boolean }) {
  const Icon = it.icon;
  return (
    <Link
      to={`/${it.id}`}
      aria-current={on ? "page" : undefined}
      data-nav={it.id || "home"}
      className={cn(
        "group flex shrink-0 flex-col items-center justify-center gap-1 text-[11px] font-medium transition-colors",
        bar ? "min-h-14 flex-1" : "h-16 w-20",
        on ? "text-ink" : "text-muted hover:text-ink",
      )}
    >
      <span className={cn("grid h-8 w-14 place-items-center rounded-full transition-colors", on ? "bg-accent/20 text-accent-soft" : "group-hover:bg-surface-2")}>
        <Icon className="size-5" />
      </span>
      {it.title}
    </Link>
  );
}
