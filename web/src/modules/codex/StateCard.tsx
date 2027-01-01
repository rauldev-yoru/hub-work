import { useEffect, useState } from "react";
import { CircleAlert, Loader2, Lock, RefreshCw, ServerCrash, WifiOff } from "lucide-react";
import { cn } from "../../lib/cn";
import { Button } from "../../ui/button";
import type { CxStatus, CxUsage } from "./api";
import { ago } from "./util";

/**
 * Connection state card (mockup 11): replaces the live parts of the list while
 * Codex is not connected; cached rows stay visible but greyed below it.
 */
export function StateCard({ status, hubDown, usage, onRetry }: { status: CxStatus | null; hubDown: boolean; usage: CxUsage | null; onRetry: () => Promise<void> }) {
  const [busy, setBusy] = useState(false);
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(t);
  }, []);
  const retry = async () => {
    setBusy(true);
    try {
      await onRetry();
    } finally {
      setBusy(false);
    }
  };
  const btn = (label: string) => (
    <Button onClick={retry} disabled={busy} className="shrink-0" data-retry>
      {busy ? <Loader2 className="animate-spin" /> : <RefreshCw />} {label}
    </Button>
  );
  const quota = usage?.fetched_at ? ` Cupo: último dato ${ago(usage.fetched_at, now)}.` : "";
  let v: { icon: React.ReactNode; title: string; text: React.ReactNode; tone: string; action?: React.ReactNode; state: string };
  if (hubDown)
    v = {
      state: "hub_down",
      icon: <ServerCrash />,
      title: "No hay conexión con el hub",
      text: "El navegador no llega al hub del homelab (¿fuera del tailnet?). Reintento solo cada pocos segundos.",
      tone: "border-bad/45",
      action: btn("Reintentar"),
    };
  else if (!status) return null;
  else if (!status.configured || status.state === "not_configured")
    v = {
      state: "not_configured",
      icon: <Lock />,
      title: "Codex no está configurado en este hub",
      text: "Falta la sección [codex] en config.toml. El módulo no aparece en el inicio mientras tanto.",
      tone: "border-line",
    };
  else if (status.state === "pc_offline")
    v = {
      state: "pc_offline",
      icon: <WifiOff />,
      title: "PC apagada",
      text: `Codex vive en la PC. Los hilos y las aprobaciones aparecen solos cuando vuelva.${quota}`,
      tone: "border-line",
      action: btn("Reintentar"),
    };
  else if (status.state === "bridge_down")
    v = {
      state: "bridge_down",
      icon: <CircleAlert />,
      title: "El servidor de Codex en la PC no responde",
      text: (
        <>
          La PC está encendida pero codex-bridge no contesta{status.last_error ? <span className="font-mono text-[12.5px]"> ({status.last_error})</span> : null}. Reintento automático con
          espera creciente; si sigue así, abre la app de Codex en la PC.
        </>
      ),
      tone: "border-bad/45",
      action: btn("Reintentar ahora"),
    };
  else if (status.state === "connecting")
    v = {
      state: "connecting",
      icon: <Loader2 className="animate-spin" />,
      title: "Conectando con la PC…",
      text: status.since ? `Primer intento ${ago(status.since, now)}.` : "Intento en curso.",
      tone: "border-accent/50",
    };
  else return null;
  return (
    <div className={cn("mb-5 flex flex-col gap-3 rounded-2xl border bg-surface px-4 py-3.5 sm:flex-row sm:items-center sm:px-5", v.tone)} data-state-card={v.state} role="status">
      <div className="flex min-w-0 flex-1 gap-3">
        <span className="mt-0.5 shrink-0 text-muted [&_svg]:size-5">{v.icon}</span>
        <div className="min-w-0">
          <div className="font-semibold">{v.title}</div>
          <p className="mt-1 text-sm break-words text-muted">{v.text}</p>
        </div>
      </div>
      {v.action}
    </div>
  );
}
