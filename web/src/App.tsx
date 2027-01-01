import { Suspense } from "react";
import { Loader2 } from "lucide-react";
import { useRoute } from "./lib/router";
import { COMPILED, MODULES, useModules } from "./modules/registry";
import { Layout } from "./shell/Layout";
import Home from "./shell/Home";
import { Empty } from "./ui/card";
import { Toaster } from "./ui/toast";

export default function App() {
  const route = useRoute();
  const id = route.split("/")[1] ?? "";
  const { visible } = useModules();
  // lookup in the COMPILED list: a deep link to a hidden module says so, never 404
  const mod = COMPILED.find((m) => m.id === id);
  const hidden = mod && !visible.includes(mod);
  const Page = mod?.component;
  return (
    <Toaster>
      <Layout route={route}>
        {/* no transform on full-screen modules: it would offset their fixed canvas */}
        <div key={id} className={mod?.fullscreen && !hidden ? undefined : "anim-page"}>
          {id === "" ? (
            <Home />
          ) : hidden ? (
            <Empty>“{mod.title}” no está configurado en este hub.</Empty>
          ) : Page ? (
            <Suspense fallback={<Loader2 className="mx-auto mt-24 size-6 animate-spin text-muted" />}>
              <Page />
            </Suspense>
          ) : MODULES.some((m) => m.id === id) ? (
            <Empty>“{MODULES.find((m) => m.id === id)?.title}” llega pronto.</Empty>
          ) : (
            <Empty>No existe el módulo “{id}”.</Empty>
          )}
        </div>
      </Layout>
    </Toaster>
  );
}
