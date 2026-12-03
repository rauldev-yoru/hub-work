import { useEffect, useState } from "react";
import { Badge } from "../ui/badge";
import { homelab, type Payload } from "./system/api";

// One shared poll for both homelab tiles so the home screen makes a single request.
let cache: { at: number; p: Promise<Payload> } | null = null;
const status = () => {
  if (!cache || Date.now() - cache.at > 10000) cache = { at: Date.now(), p: homelab.status() };
  return cache.p;
};
function useHomelab() {
  const [d, setD] = useState<Payload | null>(null);
  const [bad, setBad] = useState(false);
  useEffect(() => {
    let alive = true;
    const t = () => status().then((p) => alive && (setD(p), setBad(false))).catch(() => alive && setBad(true));
    t();
    const i = setInterval(t, 15000);
    return () => { alive = false; clearInterval(i); };
  }, []);
  return { d, bad };
}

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

export function SystemStatus() {
  const { d, bad } = useHomelab();
  if (bad) return <Badge tone="bad" dot>sin datos</Badge>;
  if (!d) return null;
  return <Badge className="tabular-nums">CPU {d.system.cpu_percent.toFixed(0)}% · RAM {d.system.ram_percent.toFixed(0)}%</Badge>;
}

export function ServicesStatus() {
  const { d, bad } = useHomelab();
  if (bad) return <Badge tone="bad" dot>sin datos</Badge>;
  if (!d) return null;
  const s = d.summary;
  return s.services_down ? (
    <Badge tone="warn" dot className="tabular-nums">{s.services_down} con problemas</Badge>
  ) : (
    <Badge tone="ok" dot className="tabular-nums">{s.services_up} activos</Badge>
  );
}
