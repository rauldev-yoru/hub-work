import { cn } from "../lib/cn";

export type Tone = "neutral" | "accent" | "ok" | "warn" | "bad" | "info";
const T: Record<Tone, string> = {
  neutral: "border-line text-muted bg-surface-2/60",
  accent: "border-accent/40 text-accent-soft bg-accent/12",
  ok: "border-ok/35 text-ok bg-ok/10",
  warn: "border-warn/35 text-warn bg-warn/10",
  bad: "border-bad/35 text-bad bg-bad/10",
  info: "border-info/35 text-info bg-info/10",
};

export function Badge({
  tone = "neutral",
  dot,
  className,
  children,
}: {
  tone?: Tone;
  dot?: boolean;
  className?: string;
  children: React.ReactNode;
}) {
  return (
    <span
      className={cn(
        "inline-flex h-6 items-center gap-1.5 rounded-full border px-2.5 text-xs font-medium leading-none whitespace-nowrap",
        T[tone],
        className,
      )}
    >
      {dot && <span className="size-1.5 rounded-full bg-current" />}
      {children}
    </span>
  );
}
