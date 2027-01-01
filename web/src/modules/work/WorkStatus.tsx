import { useEffect, useState } from "react";
import { Badge } from "../../ui/badge";

/** Home tile badge: branch of the hub's active worktree. */
export function WorkStatus() {
  const [a, setA] = useState<{ branch: string | null } | null | undefined>(undefined);
  useEffect(() => {
    fetch("/api/active").then((r) => (r.ok ? r.json() : null)).then(setA).catch(() => setA(null));
  }, []);
  if (a === undefined) return null;
  return a?.branch ? (
    <Badge tone="accent" dot className="max-w-[60%]"><span className="truncate font-mono">{a.branch.split("/").pop()}</span></Badge>
  ) : (
    <Badge>sin contexto</Badge>
  );
}
