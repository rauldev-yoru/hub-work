import { useEffect } from "react";
import { X } from "lucide-react";
import { cn } from "../lib/cn";
import { Button } from "./button";

/**
 * Dialog that becomes a bottom sheet on narrow screens (thumb-reachable on tablets/phones)
 * and a centered dialog on wide ones. Esc / backdrop closes.
 */
export function Sheet(props: {
  open: boolean;
  onClose: () => void;
  title: React.ReactNode;
  description?: React.ReactNode;
  children: React.ReactNode;
  footer?: React.ReactNode;
  size?: "md" | "lg" | "xl";
}) {
  const { open, onClose } = props;
  useEffect(() => {
    if (!open) return;
    const k = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("keydown", k);
    const prev = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    return () => {
      window.removeEventListener("keydown", k);
      document.body.style.overflow = prev;
    };
  }, [open, onClose]);
  if (!open) return null;
  return (
    <div className="fixed inset-0 z-50 flex items-end justify-center sm:items-center sm:p-6" role="dialog" aria-modal="true">
      <div className="anim-fade absolute inset-0 bg-black/65 backdrop-blur-[2px]" onClick={onClose} />
      <div
        className={cn(
          "anim-rise relative flex max-h-[92dvh] w-full flex-col rounded-t-3xl border border-line bg-surface shadow-2xl sm:rounded-3xl",
          props.size === "xl" ? "sm:max-w-5xl" : props.size === "lg" ? "sm:max-w-2xl" : "sm:max-w-lg",
        )}
      >
        <div className="mx-auto mt-2.5 h-1.5 w-12 rounded-full bg-line sm:hidden" />
        <div className="flex items-start gap-3 px-5 pt-4 pb-3 sm:px-6 sm:pt-5">
          <div className="min-w-0">
            <h3 className="text-base font-semibold tracking-tight">{props.title}</h3>
            {props.description && <p className="mt-1 text-sm text-muted">{props.description}</p>}
          </div>
          <Button variant="ghost" size="icon" className="-mr-2 -mt-1 ml-auto" onClick={onClose} aria-label="Cerrar">
            <X />
          </Button>
        </div>
        <div className="min-h-0 flex-1 overflow-auto px-5 pb-4 sm:px-6">{props.children}</div>
        {props.footer && (
          <div className="flex flex-col-reverse gap-2 border-t border-line px-5 py-4 pb-[max(1rem,env(safe-area-inset-bottom))] sm:flex-row sm:justify-end sm:px-6">
            {props.footer}
          </div>
        )}
      </div>
    </div>
  );
}
