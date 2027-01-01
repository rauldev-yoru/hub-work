import type { CxApproval, CxThread } from "./api";
import { HUB_ORIGINATOR } from "./api";

/** "hace 12 s" / "hace 2 min" / "ayer"… from a ms timestamp. */
export function ago(ms: number | null | undefined, now = Date.now()): string {
  if (!ms) return "";
  const s = Math.max(0, (now - ms) / 1000);
  if (s < 10) return "ahora";
  if (s < 60) return `hace ${Math.round(s)} s`;
  if (s < 3600) return `hace ${Math.round(s / 60)} min`;
  if (s < 86400) return `hace ${Math.round(s / 3600)} h`;
  if (s < 2 * 86400) return "ayer";
  return `hace ${Math.round(s / 86400)} d`;
}

/** Seconds → "48 s" / "1 min 20 s" / "1 h 5 min". */
export function dur(secs: number): string {
  const s = Math.max(0, Math.round(secs));
  if (s < 60) return `${s} s`;
  if (s < 3600) return `${Math.floor(s / 60)} min${s % 60 ? ` ${s % 60} s` : ""}`;
  return `${Math.floor(s / 3600)} h${Math.floor((s % 3600) / 60) ? ` ${Math.floor((s % 3600) / 60)} min` : ""}`;
}

/** Codex timestamps are unix SECONDS; approvals/events use ms. */
export const secToMs = (s: number | null | undefined) => (s ? (s < 1e12 ? s * 1000 : s) : null);

const EFFORT: Record<string, string> = { minimal: "mínimo", low: "bajo", medium: "medio", high: "alto", xhigh: "máximo" };
export const effortLabel = (e: string | null | undefined) => (e ? EFFORT[e] ?? e : null);

/** Model id → short label for dense rows (drops a `gpt-<version>-` prefix). */
export const modelLabel = (m: string | null | undefined) => (m ? m.replace(/^gpt-[\d.]+-/, "") || m : null);

export const SANDBOX: Record<string, { title: string; sub: string; short: string }> = {
  "workspace-write": { title: "Puede escribir en el proyecto", sub: "workspace-write · pide aprobación para salir de la carpeta", short: "puede escribir en el proyecto" },
  "read-only": { title: "Solo lectura", sub: "read-only · no cambia archivos", short: "solo lectura" },
};

export const isHubThread = (t: CxThread) => t.originator === HUB_ORIGINATOR;

export const isRunning = (t: CxThread) => t.status === "active" || t.turn?.status === "inProgress";
export const isWaiting = (t: CxThread) => t.pending_approvals > 0 || t.active_flags.some((f) => f.startsWith("waitingOn"));

export type RowState = { label: string; tone: "warn" | "accent" | "neutral" | "bad" };
export function rowState(t: CxThread): RowState {
  if (isWaiting(t)) return { label: "espera aprobación", tone: "warn" };
  if (isRunning(t)) return { label: "trabajando", tone: "accent" };
  if (t.status === "systemError") return { label: "error", tone: "bad" };
  if (t.status === "notLoaded") return { label: "no cargado", tone: "neutral" };
  return { label: "libre", tone: "neutral" };
}

export const threadTitle = (t: Pick<CxThread, "name" | "preview" | "id">) =>
  t.name?.trim() || t.preview?.split("\n")[0]?.slice(0, 80) || `Hilo ${t.id.slice(0, 8)}`;

/** Last path segment (Windows or POSIX). */
export const baseName = (p: string | null | undefined) => (p ? p.replace(/[\\/]+$/, "").split(/[\\/]/).pop() ?? p : "");

/** Headline of an approval (banner / card title). */
export function approvalTitle(a: CxApproval): string {
  switch (a.kind) {
    case "command":
      return "Codex quiere ejecutar un comando";
    case "file_change": {
      const n = a.file_changes.length || a.files.length;
      return n ? `Codex quiere modificar ${n} ${n === 1 ? "archivo" : "archivos"}` : "Codex quiere modificar archivos";
    }
    case "permissions":
      return "Codex pide permisos adicionales";
    case "elicitation":
      return "Una herramienta de Codex pide datos";
    case "user_input":
      return "Codex te hace una pregunta";
    default:
      return "Codex espera una respuesta";
  }
}

/** Short verb phrase for the list banner: "Ejecutar comando en «x»". */
export function approvalAction(a: CxApproval): string {
  switch (a.kind) {
    case "command":
      return "Ejecutar comando";
    case "file_change": {
      const n = a.file_changes.length || a.files.length;
      return n ? `Modificar ${n} ${n === 1 ? "archivo" : "archivos"}` : "Modificar archivos";
    }
    case "permissions":
      return "Permisos adicionales";
    default:
      return "Responder";
  }
}

/** Decisions offered (empty list = the kind's defaults). */
export function offers(a: CxApproval, d: string): boolean {
  const av = a.available_decisions;
  if (av.length) return av.includes(d);
  switch (a.kind) {
    case "command":
      // acceptForSession only when the request offers it explicitly (D14)
      return d !== "acceptForSession";
    case "file_change":
    case "permissions":
      return true;
    default:
      // elicitation / user input: only dismiss from the hub
      return d === "decline" || d === "cancel";
  }
}

export const canAnswerHere = (a: CxApproval) => a.kind === "command" || a.kind === "file_change" || a.kind === "permissions";
