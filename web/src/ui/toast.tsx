import { createContext, useCallback, useContext, useState } from "react";
import { CircleAlert, CircleCheck, X } from "lucide-react";
import { cn } from "../lib/cn";

type T = { id: number; text: string; bad: boolean };
const Ctx = createContext<(text: string, bad?: boolean) => void>(() => {});
export const useToast = () => useContext(Ctx);

export function Toaster({ children }: { children: React.ReactNode }) {
  const [items, setItems] = useState<T[]>([]);
  const drop = (id: number) => setItems((t) => t.filter((x) => x.id !== id));
  const push = useCallback((text: string, bad = false) => {
    const id = Date.now() + Math.random();
    setItems((t) => [...t.slice(-3), { id, text, bad }]);
    setTimeout(() => drop(id), bad ? 9000 : 4000);
  }, []);
  return (
    <Ctx.Provider value={push}>
      {children}
      <div className="pointer-events-none fixed inset-x-3 bottom-[calc(5.5rem+env(safe-area-inset-bottom))] z-[60] flex flex-col items-center gap-2 md:inset-x-auto md:right-6 md:bottom-6 md:items-end">
        {items.map((t) => (
          <div
            key={t.id}
            className={cn(
              "anim-rise pointer-events-auto flex w-full max-w-sm items-start gap-3 rounded-2xl border bg-surface-2/95 px-4 py-3 text-sm shadow-2xl backdrop-blur",
              t.bad ? "border-bad/40" : "border-line",
            )}
          >
            {t.bad ? <CircleAlert className="mt-0.5 size-4 shrink-0 text-bad" /> : <CircleCheck className="mt-0.5 size-4 shrink-0 text-ok" />}
            <span className="min-w-0 flex-1 break-words">{t.text}</span>
            <button className="-m-2 grid size-9 place-items-center text-muted hover:text-ink" onClick={() => drop(t.id)} aria-label="Cerrar aviso">
              <X className="size-4" />
            </button>
          </div>
        ))}
      </div>
    </Ctx.Provider>
  );
}
