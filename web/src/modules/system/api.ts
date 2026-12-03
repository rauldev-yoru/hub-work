// Types mirror homelab-hub (~/projects/homelab-hub/web/src/types.ts); served via hub-server's /api/homelab proxy.
export type ServiceStatus = "up" | "down" | "timeout" | "degraded" | "unknown";

export interface Service {
  url: string;
  tailnet_port: number | null;
  local_port: number | null;
  name: string;
  description: string;
  group: string;
  container: string | null;
  self: boolean;
  linkless: boolean;
  status: ServiceStatus;
  code: number | null;
  latency_ms: number | null;
}
export interface Container { name: string; image: string; state: string; status: string; ports: number[]; running: boolean }
export interface Disk { label: string; mount: string; total_gb: number; used_gb: number; free_gb: number; percent: number }
export interface Gpu { util: number; mem_used_mb: number; mem_total_mb: number; temp_c: number; name: string }
export interface SystemStats {
  hostname: string;
  os: string;
  uptime_human: string;
  cpu_percent: number;
  cpu_count: number;
  load_1m: number;
  cpu_temp_c: number | null;
  ram_total_gb: number;
  ram_used_gb: number;
  ram_percent: number;
  swap_percent: number;
  disks: Disk[];
  gpu: Gpu | null;
}
export interface Summary { services_total: number; services_up: number; services_down: number; containers_running: number; containers_total: number }
export interface Payload {
  generated_at: string;
  system: SystemStats;
  services: Service[];
  containers: Container[];
  summary: Summary;
}
export interface HistPoint { ts: number; cpu: number; ram: number; gpu: number | null; load: number }
export interface Event { ts: number; service: string; status: ServiceStatus }

async function get<T>(path: string): Promise<T> {
  const r = await fetch(`/api/homelab${path}`);
  const d = await r.json().catch(() => null);
  if (!r.ok) throw new Error(d?.error ?? d?.detail ?? `HTTP ${r.status}`);
  return d as T;
}

export const homelab = {
  status: (refresh = false) => get<Payload>(`/status${refresh ? "?refresh=true" : ""}`),
  history: (hours = 24) => get<{ points: HistPoint[] }>(`/history?hours=${hours}&points=96`),
  events: () => get<{ events: Event[] }>("/events?hours=168&limit=20"),
};
