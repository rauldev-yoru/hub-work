import { Gauge } from "lucide-react";
import { Card, Empty } from "../../ui/card";
import { Badge } from "../../ui/badge";
import { ErrorBox, PageHeader } from "../../shell/Page";
import { ActivityRow, SliceMeter } from "./ActivityBits";
import { useActivity } from "./useActivity";
import { useState } from "react";
import { Button } from "../../ui/button";
import { ProjectSwitcher, useProject } from "../../lib/project";
import type { ActivitySnapshot } from "./api";

export default function ActivityModule() {
  const { data: raw, error } = useActivity();
  const { project, projects } = useProject();
  const [all, setAll] = useState(() => localStorage.getItem("hw.activity.all") === "1");
  const mine = <T extends { project?: string | null }>(xs: T[]) =>
    all || projects.length < 2 || !project ? xs : xs.filter((i) => !i.project || i.project === project);
  const data: ActivitySnapshot | null = raw && { ...raw, running: mine(raw.running), queued: mine(raw.queued), recent: mine(raw.recent) };
  return (
    <>
      <PageHeader
        title="Actividad"
        subtitle="Validaciones del hub, y tsc/lint/tests/build de agentes y procesos en los worktrees (server + WSL)"
        actions={
          data && (
            <>
              <ProjectSwitcher />
              {projects.length > 1 && (
                <Button
                  onClick={() => {
                    localStorage.setItem("hw.activity.all", all ? "0" : "1");
                    setAll(!all);
                  }}
                >
                  {all ? "Todos los proyectos" : `Solo ${project}`}
                </Button>
              )}
              <Badge tone={data.heavy_running >= data.max_heavy_jobs ? "warn" : "neutral"} className="tabular-nums">
                <Gauge className="size-3.5" /> pesados {data.heavy_running}/{data.max_heavy_jobs}
              </Badge>
              {data.offline.map((s) => <Badge key={s}>{s === "wsl" ? "WSL offline" : "server offline"}</Badge>)}
            </>
          )
        }
      />
      {error && <ErrorBox>{error}</ErrorBox>}
      {data && data.slices.length > 0 && (
        <section className="mb-6 grid gap-2 md:grid-cols-2">
          {data.slices.map((s) => <SliceMeter key={`${s.side}`} s={s} />)}
        </section>
      )}
      <Section title="En curso" n={data?.running.length}>
        {data && data.running.length === 0 && <Empty>Nada corriendo ahora.</Empty>}
        {data?.running.map((it) => <ActivityRow key={it.key} it={it} />)}
      </Section>
      {!!data?.queued.length && (
        <Section title="En cola" n={data.queued.length}>
          {data.queued.map((it) => <ActivityRow key={it.key} it={it} />)}
        </Section>
      )}
      <Section title="Recientes" n={data?.recent.length}>
        {data?.recent.map((it) => <ActivityRow key={it.key} it={it} />)}
      </Section>
    </>
  );
}

function Section({ title, n, children }: { title: string; n?: number; children: React.ReactNode }) {
  return (
    <Card className="mb-6 p-4 sm:p-5">
      <h2 className="mb-3 flex items-center gap-2 font-display text-lg font-semibold">
        {title} {n != null && <span className="text-sm font-normal text-muted tabular-nums">{n}</span>}
      </h2>
      <div className="grid gap-2">{children}</div>
    </Card>
  );
}
