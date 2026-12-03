import { cn } from "../lib/cn";

export function Card({ className, ...rest }: React.HTMLAttributes<HTMLDivElement>) {
  return <div className={cn("rounded-2xl border border-line bg-surface", className)} {...rest} />;
}

export function SectionTitle({
  icon,
  children,
  aside,
}: {
  icon?: React.ReactNode;
  children: React.ReactNode;
  aside?: React.ReactNode;
}) {
  return (
    <div className="mb-3 flex items-center gap-2.5">
      {icon && <span className="text-muted [&_svg]:size-[18px]">{icon}</span>}
      <h2 className="text-[15px] font-semibold tracking-tight">{children}</h2>
      {aside && <div className="ml-auto flex items-center gap-2">{aside}</div>}
    </div>
  );
}

export function Meter({ value, tone }: { value: number; tone?: "accent" | "ok" | "warn" | "bad" }) {
  const t = tone ?? (value >= 90 ? "bad" : value >= 75 ? "warn" : "accent");
  const bg = { accent: "bg-accent", ok: "bg-ok", warn: "bg-warn", bad: "bg-bad" }[t];
  return (
    <div className="h-2 w-full overflow-hidden rounded-full bg-surface-3">
      <div className={cn("h-full rounded-full transition-[width] duration-700", bg)} style={{ width: `${Math.min(100, Math.max(0, value))}%` }} />
    </div>
  );
}

export function Empty({ children }: { children: React.ReactNode }) {
  return <div className="rounded-2xl border border-dashed border-line px-5 py-8 text-center text-sm text-muted">{children}</div>;
}
