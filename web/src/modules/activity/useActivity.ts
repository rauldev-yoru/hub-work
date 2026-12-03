import { useEffect, useState } from "react";
import { activityApi, type ActivitySnapshot } from "./api";

/**
 * One shared poll for every consumer (header indicator, Actividad view, Work cards):
 * 3s while something runs or is queued, 10s when idle; paused while the tab is hidden.
 */
type L = (s: ActivitySnapshot | null, err: string | null) => void;
const listeners = new Set<L>();
let last: ActivitySnapshot | null = null;
let lastErr: string | null = null;
let timer: ReturnType<typeof setTimeout> | null = null;

async function tick() {
  timer = null;
  if (document.visibilityState === "visible") {
    try {
      last = await activityApi.get();
      lastErr = null;
    } catch (e) {
      lastErr = e instanceof Error ? e.message : String(e);
    }
    listeners.forEach((l) => l(last, lastErr));
  }
  if (listeners.size) {
    const busy = !!last && (last.running.length > 0 || last.queued.length > 0);
    timer = setTimeout(tick, busy ? 3000 : 10000);
  }
}

/** Ask for an immediate refresh (e.g. right after starting a validation). */
export function refreshActivity() {
  if (timer) clearTimeout(timer);
  tick();
}

export function useActivity() {
  const [s, setS] = useState<{ data: ActivitySnapshot | null; error: string | null }>({ data: last, error: lastErr });
  useEffect(() => {
    const l: L = (data, error) => setS({ data, error });
    listeners.add(l);
    if (!timer) tick();
    return () => {
      listeners.delete(l);
    };
  }, []);
  return s;
}
