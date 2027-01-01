import { forwardRef, type ButtonHTMLAttributes } from "react";
import { cn } from "../lib/cn";

type Variant = "default" | "primary" | "ghost" | "destructive" | "outline" | "success";
type Size = "md" | "lg" | "icon";

const V: Record<Variant, string> = {
  default: "bg-surface-2 text-ink border border-line hover:bg-surface-3 active:bg-surface-3",
  outline: "border border-line bg-transparent text-ink hover:bg-surface-2",
  primary: "bg-accent text-white shadow-[0_0_0_1px_rgba(255,255,255,0.08)_inset,0_8px_24px_-8px_var(--color-accent)] hover:bg-accent-strong",
  ghost: "text-muted hover:text-ink hover:bg-surface-2",
  destructive: "bg-bad/12 text-bad border border-bad/35 hover:bg-bad/20",
  success: "bg-ok text-bg font-semibold shadow-[0_8px_24px_-10px_var(--color-ok)] hover:bg-ok/90",
};
const S: Record<Size, string> = {
  md: "h-11 px-4 text-sm gap-2 rounded-xl",
  lg: "h-12 px-5 text-[15px] gap-2 rounded-xl",
  icon: "size-11 rounded-xl",
};

export type ButtonProps = ButtonHTMLAttributes<HTMLButtonElement> & { variant?: Variant; size?: Size };

export const Button = forwardRef<HTMLButtonElement, ButtonProps>(function Button(
  { variant = "default", size = "md", className, type = "button", ...rest },
  ref,
) {
  return (
    <button
      ref={ref}
      type={type}
      className={cn(
        "inline-flex shrink-0 select-none items-center justify-center font-medium whitespace-nowrap transition-colors",
        "focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent disabled:pointer-events-none disabled:opacity-40",
        "[&_svg]:size-[18px] [&_svg]:shrink-0",
        V[variant],
        S[size],
        className,
      )}
      {...rest}
    />
  );
});

/** Anchor styled as a button (external links / vscode:// URLs). */
export function LinkButton({
  variant = "default",
  size = "md",
  className,
  ...rest
}: React.AnchorHTMLAttributes<HTMLAnchorElement> & { variant?: Variant; size?: Size }) {
  return (
    <a
      className={cn(
        "inline-flex shrink-0 select-none items-center justify-center font-medium whitespace-nowrap transition-colors",
        "focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent [&_svg]:size-[18px]",
        V[variant],
        S[size],
        className,
      )}
      {...rest}
    />
  );
}
