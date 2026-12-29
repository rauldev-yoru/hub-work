/** Pizarra ↔ Windows PC (hub → enishi → windows-sosa / PowerShell). */

export type ClipFormat = "image" | "file" | "path_win" | "path_wsl";
export interface Target {
  id: string;
  label: string;
  clipboard: ClipFormat[];
}
export type PizarraConfig =
  | { configured: false }
  | { configured: true; default_target: string; save_dir: string; targets: Target[] };

export interface Monitor {
  index: number;
  device: string;
  x: number;
  y: number;
  width: number;
  height: number;
  primary: boolean;
}
export interface PcWindow {
  hwnd: number;
  process: string | null;
  title: string | null;
  monitor: number | null;
  state: string;
  capturable: boolean;
}
export interface Screens {
  monitors: Monitor[];
  windows: PcWindow[];
  /** windows the PC's privacy policy excludes (not listed) */
  hidden: number;
  /** the PC has more windows than the list limit (200) */
  truncated: boolean;
}
export interface Capture {
  blob: Blob;
  width: number;
  height: number;
  slug: string;
}
export interface SendResult {
  filename: string;
  path_win: string;
  path_wsl: string | null;
  bytes: number;
  sha256: string;
  formats: string[];
  target: string;
}

/** Error with the hub's machine code (`pc_offline`, `window_excluded`…). */
export class PcError extends Error {
  constructor(
    message: string,
    public code: string,
    public status: number,
  ) {
    super(message);
  }
}

/** Human text for a failure: the hub's `error` is already final Spanish. */
export function pcErrorText(e: unknown): string {
  if (e instanceof TypeError) return "Sin conexión con el hub";
  return e instanceof Error ? e.message : String(e);
}

async function fail(r: Response): Promise<never> {
  // 413 comes from the body limit (no JSON from the hub)
  if (r.status === 413) throw new PcError("La imagen es demasiado grande (máx. 30 MB)", "too_large", 413);
  const data = await r.json().catch(() => null);
  throw new PcError(data?.error ?? `HTTP ${r.status}`, data?.code ?? "http", r.status);
}

export const pc = {
  config: async (): Promise<PizarraConfig> => {
    const r = await fetch("/api/pizarra/config");
    if (!r.ok) return fail(r);
    return r.json();
  },
  screens: async (): Promise<Screens> => {
    const r = await fetch("/api/pc/screens");
    if (!r.ok) return fail(r);
    return r.json();
  },
  capture: async (req: { kind: "monitor"; index: number } | { kind: "window"; hwnd: number }): Promise<Capture> => {
    const r = await fetch("/api/pc/capture", {
      method: "POST",
      headers: { "content-type": "application/json", "x-hub-action": "1" },
      body: JSON.stringify(req),
    });
    if (!r.ok) return fail(r);
    const blob = await r.blob();
    const w = Number(r.headers.get("x-capture-width") ?? NaN);
    const h = Number(r.headers.get("x-capture-height") ?? NaN);
    let size = { width: w, height: h };
    if (!(w > 0 && h > 0)) {
      // headers missing: read the PNG itself
      const bmp = await createImageBitmap(blob);
      size = { width: bmp.width, height: bmp.height };
      bmp.close();
    }
    return { blob, ...size, slug: r.headers.get("x-capture-slug") || "captura" };
  },
  send: async (png: Blob, target: string, slug: string): Promise<SendResult> => {
    const q = new URLSearchParams({ target, slug });
    const r = await fetch(`/api/pc/send?${q}`, {
      method: "POST",
      headers: { "content-type": "image/png", "x-hub-action": "1" },
      body: png,
    });
    if (!r.ok) return fail(r);
    return r.json();
  },
};

/** "imagen + archivo", "ruta WSL"… */
export function formatsText(f: ClipFormat[]): string {
  const t: Record<ClipFormat, string> = { image: "imagen", file: "archivo", path_win: "ruta Windows", path_wsl: "ruta WSL" };
  return f.map((x) => t[x] ?? x).join(" + ");
}
