import { MODULES } from "../modules/registry";
import { Tile } from "../ui/tile";

function greeting() {
  const h = new Date().getHours();
  return h < 12 ? "Buenos días" : h < 19 ? "Buenas tardes" : "Buenas noches";
}

export default function Home() {
  const now = new Date();
  return (
    <>
      <header className="mb-8 sm:mb-10">
        <div className="text-sm text-muted first-letter:uppercase">
          {now.toLocaleDateString("es-PE", { weekday: "long", day: "numeric", month: "long" })}
        </div>
        <h1 className="font-display mt-1 text-4xl font-semibold tracking-tight sm:text-5xl">
          {greeting()}, <span className="text-accent-soft">Raul</span>
        </h1>
      </header>
      <div className="grid grid-cols-1 gap-4 sm:grid-cols-2 sm:gap-5 xl:grid-cols-3">
        {MODULES.map((m) => (
          <Tile
            key={m.id}
            to={m.component ? `/${m.id}` : undefined}
            soon={!m.component}
            icon={<m.icon />}
            title={m.title}
            subtitle={m.subtitle}
            hue={m.hue}
            status={m.status ? <m.status /> : undefined}
          />
        ))}
      </div>
    </>
  );
}
