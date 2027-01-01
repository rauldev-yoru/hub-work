import { cn } from "../lib/cn";
import { Link } from "../lib/router";

/**
 * Launcher tile: large, whole-surface tap target; `soon` renders a disabled placeholder.
 * `compact`: one-row placeholder (icon · text · pill) that stacks with its siblings in one
 * grid cell (D11: Personal's "Próximamente" tiles).
 */
export function Tile(props: {
  to?: string;
  icon: React.ReactNode;
  title: string;
  subtitle: string;
  hue: string;
  status?: React.ReactNode;
  soon?: boolean;
  compact?: boolean;
}) {
  const soonPill = <span className="shrink-0 rounded-full border border-line px-2.5 py-1 text-[11px] font-medium text-muted">Próximamente</span>;
  const iconBox = (cls: string) => (
    <div
      className={cn("grid shrink-0 place-items-center border border-white/10", cls)}
      style={{ background: `color-mix(in oklab, ${props.hue} 22%, transparent)`, color: props.hue }}
    >
      {props.icon}
    </div>
  );
  if (props.compact) {
    return (
      <div
        className={cn(
          "relative flex min-h-24 items-center gap-3.5 overflow-hidden rounded-[20px] border px-[18px] py-4",
          props.soon ? "border-dashed border-line bg-surface/40 opacity-70" : "border-line bg-surface",
        )}
        aria-disabled={props.soon || undefined}
      >
        {iconBox("size-11 rounded-xl [&_svg]:size-[22px]")}
        <div className="min-w-0 flex-1">
          <div className="text-[17px] font-semibold tracking-tight">{props.title}</div>
          <div className="mt-0.5 text-[13px] text-muted">{props.subtitle}</div>
        </div>
        {props.soon ? soonPill : props.status}
      </div>
    );
  }
  const body = (
    <>
      <div
        className="pointer-events-none absolute -top-16 -right-10 size-48 rounded-full opacity-25 blur-3xl transition-opacity group-hover:opacity-45"
        style={{ background: props.hue }}
      />
      <div className="relative flex items-start justify-between gap-3">
        {iconBox("size-14 rounded-2xl [&_svg]:size-7")}
        {props.soon ? soonPill : props.status}
      </div>
      <div className="relative mt-auto pt-6">
        <div className="text-xl font-semibold tracking-tight">{props.title}</div>
        <div className="mt-1 text-sm text-muted">{props.subtitle}</div>
      </div>
    </>
  );
  const cls = cn(
    "group relative flex min-h-44 flex-col overflow-hidden rounded-3xl border p-5 sm:min-h-52 sm:p-6",
    props.soon
      ? "border-dashed border-line bg-surface/40 opacity-70"
      : "border-line bg-surface transition-[transform,border-color] duration-200 hover:border-accent/50 active:scale-[0.985] focus-visible:outline-2 focus-visible:outline-accent",
  );
  if (props.soon || !props.to) return <div className={cls} aria-disabled>{body}</div>;
  return (
    <Link to={props.to} className={cls}>
      {body}
    </Link>
  );
}
