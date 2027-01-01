import { House } from "lucide-react";
import { cn } from "../lib/cn";
import { Link } from "../lib/router";
import { COMPILED as LIVE } from "../modules/registry";
import { ActivityIndicator } from "../modules/activity/ActivityIndicator";
import { UnlockChip } from "../modules/unlock/Unlock";

const items = [{ id: "", title: "Inicio", icon: House }, ...LIVE.map((m) => ({ id: m.id, title: m.title, icon: m.icon }))];

/**
 * Side rail (≥ md: tablets landscape/PC — thumb-reachable on the left edge)
 * and a bottom tab bar on narrow screens.
 */
export function Layout({ route, children }: { route: string; children: React.ReactNode }) {
  const current = route.split("/")[1] ?? "";
  const fullscreen = LIVE.some((m) => m.id === current && m.fullscreen);
  return (
    <div className="min-h-dvh md:pl-24">
      {!fullscreen && (
        <div className="fixed top-3 right-3 z-50 flex items-center gap-2">
          <UnlockChip />
          {current !== "actividad" && <ActivityIndicator />}
        </div>
      )}
      <nav className="fixed inset-y-0 left-0 z-40 hidden w-24 flex-col items-center gap-2 border-r border-line bg-surface/80 py-5 backdrop-blur md:flex">
        <Link to="/" className="mb-4 grid size-12 place-items-center rounded-2xl bg-accent font-display text-lg font-bold text-white shadow-[0_8px_30px_-8px_var(--color-accent)]" aria-label="Homelab">
          H
        </Link>
        {items.map((it) => (
          <NavItem key={it.id} it={it} on={current === it.id} />
        ))}
      </nav>

      <main className="mx-auto max-w-7xl px-4 pt-6 pb-[calc(6.5rem+env(safe-area-inset-bottom))] sm:px-6 md:px-8 md:pt-10 md:pb-12">
        {children}
      </main>

      <nav className="fixed inset-x-0 bottom-0 z-40 flex border-t border-line bg-surface/90 px-2 pt-1.5 pb-[max(0.375rem,env(safe-area-inset-bottom))] backdrop-blur md:hidden">
        {items.map((it) => (
          <NavItem key={it.id} it={it} on={current === it.id} bar />
        ))}
      </nav>
    </div>
  );
}

function NavItem({ it, on, bar }: { it: (typeof items)[number]; on: boolean; bar?: boolean }) {
  const Icon = it.icon;
  return (
    <Link
      to={`/${it.id}`}
      aria-current={on ? "page" : undefined}
      className={cn(
        "group flex flex-col items-center justify-center gap-1 text-[11px] font-medium transition-colors",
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
