import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import { KeyRound, Loader2, Lock, LockOpen, PenLine } from "lucide-react";
import { api, type LockState, type UnlockResult, type UnlockStatus } from "../work/public";
import { cn, errText } from "../../lib/cn";
import { Badge } from "../../ui/badge";
import { Button } from "../../ui/button";
import { Sheet } from "../../ui/sheet";

// ── shared store: one poll for every chip/card on the page ─────────────────
type Snap = { data: UnlockStatus | null; at: number; error: string | null };
let snap: Snap = { data: null, at: 0, error: null };
const subs = new Set<() => void>();
let timer: ReturnType<typeof setInterval> | null = null;
let inflight = false;
const emit = () => subs.forEach((f) => f());
export function setUnlock(data: UnlockStatus) {
  snap = { data, at: Date.now(), error: null };
  emit();
}
async function refresh() {
  if (inflight) return;
  inflight = true;
  try {
    setUnlock(await api.unlockStatus());
  } catch (e) {
    snap = { ...snap, error: errText(e) };
    emit();
  } finally {
    inflight = false;
  }
}
function subscribe(f: () => void) {
  subs.add(f);
  if (!timer) {
    refresh();
    // the server caches 10 s (30 s offline); the countdown runs client-side
    timer = setInterval(() => document.visibilityState === "visible" && refresh(), 60_000);
  }
  return () => {
    subs.delete(f);
    if (!subs.size && timer) {
      clearInterval(timer);
      timer = null;
    }
  };
}
export const useUnlock = () => useSyncExternalStore(subscribe, () => snap);

/** Seconds left now, counted down from the fetch time (no clock skew with WSL). */
function left(s: LockState | null | undefined, at: number, now: number) {
  if (!s || s.state !== "unlocked" || s.remaining_s == null) return null;
  return Math.max(0, s.remaining_s - (now - at) / 1000);
}
function useNow(on: boolean) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!on) return;
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(t);
  }, [on]);
  return now;
}
export const fmtLeft = (s: number) => {
  const m = Math.floor(s / 60);
  if (m >= 60) return `${Math.floor(m / 60)}h ${String(m % 60).padStart(2, "0")}m`;
  if (m >= 1) return `${m}m`;
  return `${Math.ceil(s)}s`;
};

type View = { tone: "ok" | "warn" | "off" | "unknown" | "offline"; text: string; title: string };
function view(snapv: Snap, now: number): View | null {
  const d = snapv.data;
  if (!d) return null;
  if (d.offline) return { tone: "offline", text: "PC offline", title: "La PC (WSL) no responde" };
  const g = d.gpg;
  const l = left(g, snapv.at, now);
  if (l != null && l > 0) {
    const bound = g?.exact === false ? "≤ " : "";
    return { tone: l < 15 * 60 ? "warn" : "ok", text: `${bound}${fmtLeft(l)}`, title: `Firma GPG desbloqueada${g?.source ? ` (desde ${g.source === "hub" ? "el hub" : "la terminal"})` : ""}` };
  }
  if (g?.state === "unknown") return { tone: "unknown", text: "abierta", title: "Firma desbloqueada (tiempo desconocido: se abrió fuera del hub sin registro)" };
  return { tone: "off", text: "bloqueada", title: d.error ?? "Firma GPG bloqueada" };
}
const TONE: Record<View["tone"], string> = {
  ok: "border-ok/40 text-ok",
  warn: "border-warn/50 text-warn",
  unknown: "border-ok/30 text-ok/80",
  off: "border-line text-muted hover:text-ink",
  offline: "border-line text-muted/70",
};

/** Global chip (header, next to the activity chip): live countdown, opens the sheet. */
export function UnlockChip({ className }: { className?: string }) {
  const s = useUnlock();
  const on = s.data?.gpg?.state === "unlocked";
  const now = useNow(on);
  const [open, setOpen] = useState(false);
  const v = view(s, now);
  if (!v) return null;
  return (
    <>
      <button
        type="button"
        onClick={() => setOpen(true)}
        title={v.title}
        aria-label={`Firma: ${v.text}`}
        className={cn("flex min-h-11 items-center gap-2 rounded-full border bg-surface/90 px-3 text-sm backdrop-blur transition-colors", TONE[v.tone], className)}
      >
        {v.tone === "off" || v.tone === "offline" ? <Lock className="size-4" /> : <LockOpen className="size-4" />}
        <span className="tabular-nums">Firma: {v.text}</span>
      </button>
      <UnlockSheet open={open} onClose={() => setOpen(false)} />
    </>
  );
}

function StateLine({ name, s, at, now, ssh }: { name: string; s: LockState | null | undefined; at: number; now: number; ssh?: boolean }) {
  if (!s) return null;
  const l = left(s, at, now);
  const [on, off] = ssh ? ["cargada", "no cargada"] : ["desbloqueada", "bloqueada"];
  return (
    <div className="flex flex-wrap items-center gap-2">
      <span className="w-24 text-muted">{name}</span>
      {l != null && l > 0 ? (
        <Badge tone={l < 15 * 60 ? "warn" : "ok"} dot className="tabular-nums">
          {on} · {s.exact ? "" : "≤ "}{fmtLeft(l)}
        </Badge>
      ) : s.state === "unknown" ? (
        <Badge tone="ok">{on} (tiempo desconocido)</Badge>
      ) : (
        <Badge>{off}</Badge>
      )}
      {s.source && l != null && <span className="text-xs text-muted">desde {s.source === "hub" ? "el hub" : "la terminal"}</span>}
    </div>
  );
}

/** Work header strip: same status + button, next to "Actualizar main". */
export function UnlockBar() {
  const s = useUnlock();
  const now = useNow(s.data?.gpg?.state === "unlocked" || s.data?.ssh?.state === "unlocked");
  const [open, setOpen] = useState(false);
  if (!s.data) return null;
  return (
    <div className="mb-5 flex min-h-16 flex-wrap items-center gap-3 rounded-2xl border border-line bg-surface px-4 py-3 text-sm">
      <PenLine className="size-5 shrink-0 text-muted" />
      <b>Firma WSL</b>
      {s.data.offline ? (
        <Badge tone="warn" dot>offline</Badge>
      ) : (
        // phones: the state lines get their own row below title + button (badges never covered)
        <div className="grid min-w-0 flex-1 gap-1 max-sm:order-last max-sm:basis-full">
          <StateLine name="GPG" s={s.data.gpg} at={s.at} now={now} />
          <StateLine name="SSH GitHub" ssh s={s.data.ssh} at={s.at} now={now} />
        </div>
      )}
      <Button className="ml-auto" onClick={() => setOpen(true)} disabled={s.data.offline}>
        <KeyRound /> Desbloquear firma
      </Button>
      <UnlockSheet open={open} onClose={() => setOpen(false)} />
    </div>
  );
}

/**
 * Human-only "Desbloquear firma": the passphrase goes once over HTTPS (tailnet)
 * to gpg's stdin in WSL (loopback pinentry) and is cleared from the field right
 * away; nothing is stored. Optionally loads the ssh key too.
 */
export function UnlockSheet({ open, onClose }: { open: boolean; onClose: () => void }) {
  const s = useUnlock();
  const now = useNow(open);
  const pass = useRef<HTMLInputElement>(null);
  const sshPass = useRef<HTMLInputElement>(null);
  const [hasPass, setHasPass] = useState(false);
  const [ssh, setSsh] = useState(false);
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<UnlockResult | null>(null);
  const [error, setError] = useState<string | null>(null);
  const d = s.data;
  const gpgOpen = d?.gpg?.state === "unlocked" || d?.gpg?.state === "unknown";
  const sshLocked = d?.ssh?.state === "locked";

  useEffect(() => {
    if (!open) return;
    setResult(null);
    setError(null);
    setHasPass(false);
    setSsh(snap.data?.ssh?.state === "locked" && (snap.data?.gpg?.state === "unlocked" || snap.data?.gpg?.state === "unknown"));
    refresh();
    setTimeout(() => pass.current?.focus(), 50);
  }, [open]);

  async function go() {
    const pp = pass.current?.value ?? "";
    const sp = sshPass.current?.value ?? "";
    // clear immediately: never kept in the page
    if (pass.current) pass.current.value = "";
    if (sshPass.current) sshPass.current.value = "";
    setHasPass(false);
    setBusy(true);
    setError(null);
    try {
      const r = await api.unlock(pp, ssh && sshLocked, sp);
      setResult(r);
      setUnlock(r.status);
    } catch (e) {
      setError(errText(e));
    } finally {
      setBusy(false);
    }
  }

  const done = result?.ok;
  return (
    <Sheet
      open={open}
      onClose={onClose}
      title="Desbloquear firma · WSL"
      description="Carga tu llave GPG de firma en el gpg-agent del PC para que los commits firmados funcionen (y opcionalmente la llave SSH)."
      footer={
        <>
          <Button onClick={onClose}>{done ? "Cerrar" : "Cancelar"}</Button>
          {!done && (
            <Button variant="primary" onClick={go} disabled={busy || !hasPass || !!d?.offline}>
              {busy ? <Loader2 className="animate-spin" /> : <KeyRound />} Desbloquear
            </Button>
          )}
        </>
      }
    >
      <div className="grid gap-3 text-sm">
        {d && !d.offline && (
          <div className="grid gap-1.5 rounded-xl border border-line p-3">
            <StateLine name="GPG" s={d.gpg} at={s.at} now={now} />
            <StateLine name="SSH GitHub" ssh s={d.ssh} at={s.at} now={now} />
            {d.ssh && d.ssh_key && (
              <span className="text-xs text-muted">
                llave GitHub <span className="font-mono">{d.ssh_key}</span>
                {d.ssh_fingerprint && <span className="font-mono"> · {d.ssh_fingerprint}</span>}
              </span>
            )}
            {d.ssh && d.ssh_other_keys.length > 0 && (
              <span className="text-xs text-muted">otras llaves en el agente (no sirven para GitHub): {d.ssh_other_keys.join(", ")}</span>
            )}
            {d.key && <span className="text-xs text-muted">llave <span className="font-mono">{d.key}</span> · {d.rule}</span>}
          </div>
        )}
        {d?.offline && <div className="rounded-xl border border-warn/40 bg-warn/10 p-3 text-xs text-warn">La PC (WSL) está apagada o sin conexión.</div>}
        {d?.error && <div className="rounded-xl border border-warn/40 bg-warn/10 p-3 text-xs text-warn">{d.error}</div>}
        {gpgOpen && !result && (
          <p className="text-xs text-muted">La firma ya está desbloqueada: no se volverá a pedir ni cambiará el tiempo restante{sshLocked ? "; puedes cargar solo la llave SSH" : ""}.</p>
        )}
        {!done && (
          <form onSubmit={(e) => { e.preventDefault(); if (hasPass) go(); }} className="grid gap-3 rounded-xl border border-accent/40 bg-accent/8 p-3">
            <label className="grid gap-2">
              <span className="flex items-center gap-2 font-medium"><KeyRound className="size-4 text-accent-soft" /> {gpgOpen && sshLocked ? "Passphrase de tu llave SSH de GitHub" : "Passphrase de tu llave GPG de firma"}</span>
              <input
                ref={pass}
                type="password"
                name="hub-gpg-passphrase"
                autoComplete="off"
                autoCapitalize="off"
                autoCorrect="off"
                spellCheck={false}
                onChange={(e) => setHasPass(e.target.value.length > 0)}
                className="h-12 rounded-xl border border-line bg-bg px-4 font-mono text-[15px] outline-none focus:border-accent/70"
                aria-label="Passphrase GPG"
              />
            </label>
            {sshLocked && (
              <>
                <label className="flex min-h-11 items-center gap-3">
                  <input type="checkbox" checked={ssh} onChange={(e) => setSsh(e.target.checked)} className="size-5 accent-[var(--color-accent)]" />
                  <span>También cargar la llave SSH de GitHub (no está en el ssh-agent) por 2 h</span>
                </label>
                {ssh && !gpgOpen && (
                  <input
                    ref={sshPass}
                    type="password"
                    name="hub-ssh-passphrase"
                    autoComplete="off"
                    placeholder="Passphrase SSH (vacío = la misma)"
                    className="h-12 rounded-xl border border-line bg-bg px-4 font-mono text-[15px] outline-none focus:border-accent/70"
                    aria-label="Passphrase SSH"
                  />
                )}
              </>
            )}
            <span className="text-xs text-muted">
              Se envía una sola vez por HTTPS (tailnet) al stdin de <span className="font-mono">gpg --pinentry-mode loopback</span> en WSL; queda en el
              gpg-agent con su TTL normal. No se guarda en disco, logs ni base de datos.
            </span>
          </form>
        )}
        {result && (
          <div className={cn("rounded-xl border p-3 text-xs whitespace-pre-wrap", result.ok ? "border-ok/40 bg-ok/10 text-ok" : "border-bad/40 bg-bad/10 text-bad")}>
            {result.messages.join("\n")}
          </div>
        )}
        {error && <div className="rounded-xl border border-bad/40 bg-bad/10 p-3 text-xs whitespace-pre-wrap text-bad">{error}</div>}
        <p className="text-xs text-muted">Acción solo tuya: los agentes solo ven el estado (no existe herramienta para desbloquear).</p>
      </div>
    </Sheet>
  );
}
