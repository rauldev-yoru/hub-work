import { Suspense } from "react";
import { Loader2 } from "lucide-react";
import { useRoute } from "./lib/router";
import { LIVE } from "./modules/registry";
import { Layout } from "./shell/Layout";
import Home from "./shell/Home";
import { Empty } from "./ui/card";
import { Toaster } from "./ui/toast";

export default function App() {
  const route = useRoute();
  const id = route.split("/")[1] ?? "";
  const mod = LIVE.find((m) => m.id === id);
  const Page = mod?.component;
  return (
    <Toaster>
      <Layout route={route}>
        <div key={id} className="anim-page">
          {id === "" ? (
            <Home />
          ) : Page ? (
            <Suspense fallback={<Loader2 className="mx-auto mt-24 size-6 animate-spin text-muted" />}>
              <Page />
            </Suspense>
          ) : (
            <Empty>No existe el módulo “{id}”.</Empty>
          )}
        </div>
      </Layout>
    </Toaster>
  );
}
