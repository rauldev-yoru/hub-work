import { useEffect, useRef, useState } from "react";
import { GitBranch, KeyRound, Laptop, Loader2, RefreshCw, Server } from "lucide-react";
import { api, type BaseSide, type BaseUpdate, type Side } from "./api";
import { cn, errText } from "../../lib/cn";
import { Badge } from "../../ui/badge";
import { Button } from "../../ui/button";
import { Sheet } from "../../ui/sheet";

const LABEL: Record<Side, string> = { server: "Server", wsl: "WSL (PC)" };
const ago = (t: number) => {
  const s = Math.max(0, Math.round(Date.now() / 1000 - t));
  if (s < 60) return "hace un momento";
  if (s < 3600) return `hace ${Math.floor(s / 60)} min`;
  if (s < 86400) return `hace ${Math.floor(s / 3600)} h`;
  return new Date(t * 1000).toLocaleDateString();
};
const short = (s: string | null | undefined) => (s ? s.slice(0, 10) : "?");

/** Per-side "main" strip in the Work header: sha, last update, "Actualizar main". */
export function BaseBar({ sides, onOpen }: { sides: BaseSide[] | null; onOpen: (s: BaseSide) => void }) {
  if (!sides) return null;
  return (
    // grid-cols-1 = minmax(0,1fr): the truncated line never widens the card; phones put the button below
    <div className="mb-5 grid grid-cols-1 gap-3 sm:grid-cols-2">
      {sides.map((s) => {
        const I = s.side === "wsl" ? Laptop : Server;
        const last = s.last;
        return (
          <div key={s.side} className="flex min-h-16 items-center gap-3 rounded-2xl border border-line bg-surface px-4 py-3 max-sm:flex-wrap">
            <I className="size-5 shrink-0 text-muted" />
            <div className="min-w-0 flex-1 text-sm">
              <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
                <b>{LABEL[s.side]}</b>
                <span className="inline-flex items-center gap-1 font-mono text-xs text-accent-soft"><GitBranch className="size-3.5" />main {short(s.sha)}</span>
                {s.offline && <Badge tone="warn" dot>offline</Badge>}
                {s.dirty && <Badge tone="warn">checkout con cambios</Badge>}
                {s.agent_ready === false && !s.offline && <Badge><KeyRound className="size-3" /> llave no cargada</Badge>}
              </div>
              <div className="mt-0.5 truncate text-xs text-muted">
                {last
                  ? `${last.status === "fail" ? "Último intento falló" : last.status === "updated" ? `Actualizado ${short(last.old_sha)} → ${short(last.new_sha)}` : "Al día"} · ${ago(last.at)}`
                  : "Sin actualizaciones desde el hub"}
                {s.current && s.current !== "main" ? ` · checkout en ${s.current}` : ""}
              </div>
            </div>
            <Button className="max-sm:w-full" onClick={() => onOpen(s)} disabled={s.offline} title="fetch + fast-forward de main en el checkout principal de este lado">
              <RefreshCw /> Actualizar main
            </Button>
          </div>
        );
      })}
    </div>
  );
}

/**
 * Human-only "Actualizar main" for one side. If the side's ssh-agent has no key
 * loaded, asks for the passphrase (password input). It is sent once and the
 * field is cleared right away; nothing is stored in the browser.
 */
export function UpdateMainSheet(props: {
  project: string;
  side: BaseSide | null;
  onClose: () => void;
  onDone: (u: BaseUpdate) => void;
}) {
  const { side } = props;
  const [busy, setBusy] = useState(false);
  const [needPass, setNeedPass] = useState(false);
  const [result, setResult] = useState<BaseUpdate | null>(null);
  const [error, setError] = useState<string | null>(null);
  const pass = useRef<HTMLInputElement>(null);
  const [hasPass, setHasPass] = useState(false);

  useEffect(() => {
    setNeedPass(side?.agent_ready === false);
    setResult(null);
    setError(null);
    setHasPass(false);
  }, [side]);

  useEffect(() => {
    if (needPass) pass.current?.focus();
  }, [needPass]);

  if (!side) return <Sheet open={false} onClose={props.onClose} title=""><div /></Sheet>;

  async function go() {
    if (!side) return;
    const pp = needPass ? pass.current?.value ?? "" : "";
    if (pass.current) pass.current.value = ""; // clear immediately: never kept in the page
    setHasPass(false);
    setBusy(true);
    setError(null);
    try {
      const u = await api.baseUpdate(props.project, side.side, pp || undefined);
      setResult(u);
      if (u.status === "needs_passphrase") setNeedPass(true);
      else if (u.status !== "fail") props.onDone(u);
    } catch (e) {
      setError(errText(e));
    } finally {
      setBusy(false);
    }
  }

  const ok = result && (result.status === "updated" || result.status === "up_to_date");
  return (
    <Sheet
      open={!!side}
      onClose={props.onClose}
      title={`Actualizar main · ${LABEL[side.side]}`}
      description={
        side.side === "wsl"
          ? "fetch de origin + fast-forward de main en el checkout principal de WSL. Solo fast-forward: si diverge o hay cambios, no toca nada."
          : "fetch de origin + fast-forward de main en el clon de solo lectura del server."
      }
      footer={
        <>
          <Button onClick={props.onClose}>{ok ? "Cerrar" : "Cancelar"}</Button>
          {!ok && (
            <Button variant="primary" onClick={go} disabled={busy || (needPass && !hasPass)}>
              {busy ? <Loader2 className="animate-spin" /> : needPass ? <KeyRound /> : <RefreshCw />}
              {needPass ? "Cargar llave y actualizar" : "Actualizar main"}
            </Button>
          )}
        </>
      }
    >
      <div className="grid gap-3 text-sm">
        <div className="flex flex-wrap items-center gap-2">
          <span className="text-muted">main local</span>
          <span className="font-mono text-accent-soft">{short(side.sha)}</span>
          {side.current && <Badge>checkout: {side.current}</Badge>}
          {side.dirty && <Badge tone="warn">cambios sin commitear: se rechazará</Badge>}
        </div>
        {needPass && !ok && (
          <form onSubmit={(e) => { e.preventDefault(); if (hasPass) go(); }} className="grid gap-2 rounded-xl border border-accent/40 bg-accent/8 p-3">
            <label className="grid gap-2">
              <span className="flex items-center gap-2 font-medium"><KeyRound className="size-4 text-accent-soft" /> Passphrase de tu llave SSH de GitHub</span>
              <span className="text-xs text-muted">
                El ssh-agent del PC no tiene la llave cargada. Se envía una sola vez por HTTPS (tailnet) y se carga en el agente por 2 h
                (<span className="font-mono">ssh-add -t 7200</span>). No se guarda en disco, logs ni base de datos.
              </span>
              <input
                ref={pass}
                type="password"
                name="hub-ssh-passphrase"
                autoComplete="off"
                autoCapitalize="off"
                autoCorrect="off"
                spellCheck={false}
                onChange={(e) => setHasPass(e.target.value.length > 0)}
                className="h-12 rounded-xl border border-line bg-bg px-4 font-mono text-[15px] outline-none focus:border-accent/70"
                aria-label="Passphrase"
              />
            </label>
          </form>
        )}
        {result && result.status !== "needs_passphrase" && (
          <div
            className={cn(
              "rounded-xl border p-3 text-xs whitespace-pre-wrap",
              result.status === "fail" ? "border-bad/40 bg-bad/10 text-bad" : "border-ok/40 bg-ok/10 text-ok",
            )}
          >
            {result.message}
          </div>
        )}
        {error && <div className="rounded-xl border border-bad/40 bg-bad/10 p-3 text-xs whitespace-pre-wrap text-bad">{error}</div>}
        <p className="text-xs text-muted">Acción solo tuya: los agentes no pueden actualizar main (no existe como herramienta).</p>
      </div>
    </Sheet>
  );
}
