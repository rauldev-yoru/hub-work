import { Cpu, HardDrive, MemoryStick, Microchip, RefreshCw, Thermometer, Timer } from "lucide-react";
import { usePoll } from "../../lib/usePoll";
import { Card, Meter, SectionTitle } from "../../ui/card";
import { Button } from "../../ui/button";
import { Badge } from "../../ui/badge";
import { PageHeader, ErrorBox } from "../../shell/Page";
import { homelab } from "./api";
import { Spark } from "./Spark";

export default function SystemModule() {
  const st = usePoll(() => homelab.status(), 10000);
  const hist = usePoll(() => homelab.history(24), 60000);
  const s = st.data?.system;
  const pts = hist.data?.points ?? [];
  return (
    <>
      <PageHeader
        title="Sistema"
        subtitle={s ? `${s.hostname} · ${s.os} · encendido ${s.uptime_human}` : "Métricas del servidor"}
        actions={
          <Button onClick={() => { st.reload(); hist.reload(); }} aria-label="Actualizar">
            <RefreshCw className={st.loading ? "animate-spin" : ""} /> Actualizar
          </Button>
        }
      />
      {st.error && <ErrorBox>{st.error}</ErrorBox>}
      {s && (
        <div className="grid gap-4">
          <div className="grid grid-cols-2 gap-3 sm:gap-4 lg:grid-cols-4">
            <Stat icon={<Cpu />} label="CPU" value={`${s.cpu_percent.toFixed(0)}%`} sub={`${s.cpu_count} hilos · carga ${s.load_1m.toFixed(1)}`} pct={s.cpu_percent} spark={pts.map((p) => p.cpu)} />
            <Stat icon={<MemoryStick />} label="RAM" value={`${s.ram_percent.toFixed(0)}%`} sub={`${s.ram_used_gb.toFixed(1)} / ${s.ram_total_gb.toFixed(0)} GB`} pct={s.ram_percent} spark={pts.map((p) => p.ram)} color="#60a5fa" />
            {s.gpu ? (
              <Stat icon={<Microchip />} label="GPU" value={`${s.gpu.util.toFixed(0)}%`} sub={`VRAM ${(s.gpu.mem_used_mb / 1024).toFixed(1)} / ${(s.gpu.mem_total_mb / 1024).toFixed(0)} GB`} pct={(s.gpu.mem_used_mb / s.gpu.mem_total_mb) * 100} spark={pts.map((p) => p.gpu ?? 0)} color="#34d399" />
            ) : (
              <Stat icon={<Microchip />} label="GPU" value="—" sub="sin datos" pct={0} spark={[]} />
            )}
            <Stat icon={<Thermometer />} label="Temperatura" value={s.cpu_temp_c != null ? `${s.cpu_temp_c.toFixed(0)}°` : "—"} sub={s.gpu ? `GPU ${s.gpu.temp_c}° · swap ${s.swap_percent.toFixed(0)}%` : `swap ${s.swap_percent.toFixed(0)}%`} pct={s.cpu_temp_c ?? 0} spark={pts.map((p) => p.load)} max={s.cpu_count} color="#fbbf24" />
          </div>
          {s.gpu && <div className="-mt-1 text-xs text-muted">GPU: {s.gpu.name} · historial 24 h en las curvas</div>}

          <Card className="p-5">
            <SectionTitle icon={<HardDrive />} aside={<Badge>{s.disks.length} volúmenes</Badge>}>Almacenamiento</SectionTitle>
            <div className="grid gap-x-8 gap-y-5 md:grid-cols-2">
              {s.disks.map((d) => (
                <div key={d.mount}>
                  <div className="mb-2 flex items-baseline gap-2">
                    <span className="font-medium">{d.label}</span>
                    <span className="truncate font-mono text-xs text-muted">{d.mount}</span>
                    <span className="ml-auto tabular-nums text-sm">{d.percent.toFixed(0)}%</span>
                  </div>
                  <Meter value={d.percent} />
                  <div className="mt-1.5 text-xs text-muted tabular-nums">
                    {d.free_gb.toFixed(0)} GB libres de {d.total_gb.toFixed(0)} GB
                  </div>
                </div>
              ))}
            </div>
          </Card>
          <div className="flex items-center gap-2 text-xs text-muted">
            <Timer className="size-3.5" /> Datos de homelab-hub · {new Date(st.data!.generated_at).toLocaleTimeString("es-PE")}
          </div>
        </div>
      )}
    </>
  );
}

function Stat(p: { icon: React.ReactNode; label: string; value: string; sub: string; pct: number; spark: number[]; max?: number; color?: string }) {
  return (
    <Card className="flex flex-col overflow-hidden p-4 sm:p-5">
      <div className="flex items-center gap-2 text-sm text-muted [&_svg]:size-4">
        {p.icon} {p.label}
      </div>
      <div className="mt-2 text-3xl font-semibold tracking-tight tabular-nums sm:text-4xl">{p.value}</div>
      <div className="mt-1 truncate text-xs text-muted">{p.sub}</div>
      <div className="-mx-4 mt-3 -mb-4 sm:-mx-5 sm:-mb-5">
        <Spark values={p.spark} max={p.max ?? 100} color={p.color} />
      </div>
    </Card>
  );
}
