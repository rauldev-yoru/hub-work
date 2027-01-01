import { useModules, type ModuleDef } from "../modules/registry";
import { Badge } from "../ui/badge";
import { Tile } from "../ui/tile";
import { SECTIONS } from "./sections";

function greeting() {
  const h = new Date().getHours();
  return h < 12 ? "Buenos días" : h < 19 ? "Buenas tardes" : "Buenas noches";
}

function ModuleTile({ m }: { m: ModuleDef }) {
  const status = m.status ? <m.status /> : m.pinned ? <Badge>Global · en todas las secciones</Badge> : undefined;
  return (
    <Tile
      to={m.component ? `/${m.id}` : undefined}
      soon={!m.component}
      compact={m.compact}
      icon={<m.icon />}
      title={m.title}
      subtitle={m.subtitle}
      hue={m.hue}
      status={status}
    />
  );
}

/** Home: one group per section (header + summary + tiles); empty sections are hidden. */
export default function Home() {
  const now = new Date();
  const { visible } = useModules();
  return (
    <>
      <header className="mb-2">
        <div className="text-sm text-muted first-letter:uppercase">
          {now.toLocaleDateString("es-PE", { weekday: "long", day: "numeric", month: "long" })}
        </div>
        <h1 className="font-display mt-1 text-4xl font-semibold tracking-tight sm:text-5xl">
          {greeting()}, <span className="text-accent-soft">Raul</span>
        </h1>
      </header>
      {SECTIONS.map((s) => {
        const mods = visible.filter((m) => m.section === s.id);
        if (!mods.length) return null;
        const full = mods.filter((m) => !m.compact);
        const mini = mods.filter((m) => m.compact);
        const Summary = mods.find((m) => m.summary)?.summary;
        return (
          <section key={s.id} aria-labelledby={`sec-${s.id}`} data-section={s.id}>
            <div className="mt-8 mb-3.5 flex items-center gap-2.5 sm:mt-9">
              <s.icon className="size-[18px] shrink-0 text-accent-soft" />
              <h2 id={`sec-${s.id}`} className="text-[15px] font-semibold tracking-wide text-muted uppercase">
                {s.title}
              </h2>
              {Summary && <Summary />}
              <span className="h-px min-w-6 flex-1 bg-line" />
            </div>
            <div className="grid grid-cols-1 gap-4 sm:grid-cols-2 sm:gap-5 xl:grid-cols-3">
              {full.map((m) => (
                <ModuleTile key={m.id} m={m} />
              ))}
              {mini.length > 0 && (
                <div className="grid content-stretch gap-4 sm:gap-5">
                  {mini.map((m) => (
                    <ModuleTile key={m.id} m={m} />
                  ))}
                </div>
              )}
            </div>
          </section>
        );
      })}
    </>
  );
}
