/**
 * Excalidraw canvas of the Pizarra (lazy chunk: only this module pays for it).
 * Owns the scene: background capture as a LOCKED image at natural size, local
 * persistence, and the PNG export ("Enviar a PC").
 *
 * Lifecycle rules (Excalidraw's componentWillUnmount empties its scene and files
 * BEFORE our effect cleanups run):
 * - persist() only reads `latest` (the arrays onChange gave us), never the API;
 * - `alive` turns false on unmount or when this instance hands over to a new one
 *   (capture / "Nuevo" write the new scene to IndexedDB and ask the module to
 *   remount Board with a new key, which also frees Excalidraw's file cache);
 * - API calls that resolve after that do nothing (markSent updates the stored
 *   meta instead, if the stored scene is the one that was sent).
 */
import { useCallback, useEffect, useMemo, useRef } from "react";
import {
  Excalidraw,
  convertToExcalidrawElements,
  exportToBlob,
  getSceneVersion,
} from "@excalidraw/excalidraw";
import "@excalidraw/excalidraw/index.css";
// dark UI chrome over a light (WYSIWYG) canvas; must load after Excalidraw's CSS
import "./pizarra.css";
import type { AppState, BinaryFileData, BinaryFiles, ExcalidrawImperativeAPI } from "@excalidraw/excalidraw/types";
import type { ExcalidrawElement, ExcalidrawFrameLikeElement, FileId, NonDeletedExcalidrawElement } from "@excalidraw/excalidraw/element/types";
import { board, type BoardMeta } from "./store";
import type { Capture } from "./api";

export interface BoardStatus {
  mode: BoardMeta["mode"];
  slug: string;
  /** nothing to export */
  empty: boolean;
  /** changed since the last successful send */
  dirty: boolean;
}

export interface BoardApi {
  /** New scene with `cap` as locked background (zoomed to fit). */
  setBackground(cap: Capture, mode: "monitor" | "ventana"): Promise<void>;
  /** New blank scene. */
  reset(): Promise<void>;
  /** PNG of the board (capture bounds at 1×, or drawn bounds + padding on
   * white) and the scene version it was taken from. */
  exportPng(): Promise<{ blob: Blob; version: number } | null>;
  /** The scene at `version` was sent successfully. */
  markSent(version: number): void;
}

const BLANK: BoardMeta = { mode: "blanco", bgId: null, slug: "blanco", sentVersion: null };
const PAD = 32;

const randomId = () => {
  const a = new Uint8Array(16);
  crypto.getRandomValues(a);
  return Array.from(a, (b) => b.toString(16).padStart(2, "0")).join("");
};

const blobToDataURL = (b: Blob) =>
  new Promise<string>((res, rej) => {
    const r = new FileReader();
    r.onload = () => res(r.result as string);
    r.onerror = () => rej(r.error);
    r.readAsDataURL(b);
  });

const live = (els: readonly ExcalidrawElement[]) => els.filter((e) => !e.isDeleted) as NonDeletedExcalidrawElement[];
/** version over LIVE elements: identical before and after a reload (only live ones are stored) */
const versionOf = (els: readonly ExcalidrawElement[]) => getSceneVersion(live(els));
const fileIds = (els: readonly ExcalidrawElement[]) =>
  new Set(live(els).flatMap((e) => (e.type === "image" && e.fileId ? [e.fileId as string] : [])));

export default function Board({
  onReady,
  onStatus,
  onRemount,
}: {
  onReady: (api: BoardApi) => void;
  onStatus: (s: BoardStatus) => void;
  /** remount Board (new key): it reloads the scene just written to IndexedDB */
  onRemount: () => void;
}) {
  const xapi = useRef<ExcalidrawImperativeAPI | null>(null);
  const meta = useRef<BoardMeta>({ ...BLANK });
  const latest = useRef<{ elements: readonly ExcalidrawElement[]; files: BinaryFiles } | null>(null);
  /** file ids already in the IndexedDB `files` store */
  const stored = useRef(new Set<string>());
  const alive = useRef(true);
  const lastVersion = useRef(-1);
  const saveTimer = useRef<number | null>(null);
  const lastStatus = useRef("");
  // a restored capture is zoomed to fit once, on the first scene change
  const needFit = useRef(true);

  const status = useCallback(
    (elements: readonly ExcalidrawElement[]) => {
      const m = meta.current;
      const drawn = live(elements).some((e) => e.id !== m.bgId);
      const s: BoardStatus = {
        mode: m.mode,
        slug: m.slug,
        empty: live(elements).length === 0,
        dirty: drawn && m.sentVersion !== versionOf(elements),
      };
      const k = JSON.stringify(s);
      if (k !== lastStatus.current) {
        lastStatus.current = k;
        onStatus(s);
      }
    },
    [onStatus],
  );

  /** Save `latest`: elements + meta every time, image files only once. */
  const persist = useCallback(() => {
    const s = latest.current;
    if (!s) return;
    const keep = fileIds(s.elements);
    const newFiles = [...keep].filter((id) => !stored.current.has(id) && s.files[id]).map((id) => s.files[id] as BinaryFileData);
    board
      .save({ elements: live(s.elements), meta: meta.current }, newFiles, keep)
      .then(() => newFiles.forEach((f) => stored.current.add(f.id)))
      .catch(() => {
        /* quota / private mode: the board still works, just not persisted */
      });
  }, []);

  const schedule = useCallback(() => {
    if (saveTimer.current !== null) window.clearTimeout(saveTimer.current);
    saveTimer.current = window.setTimeout(() => {
      saveTimer.current = null;
      persist();
    }, 600);
  }, [persist]);

  /** Stop this instance: flush a pending save (unless handing over) and go inert. */
  const retire = useCallback(
    (flush: boolean) => {
      if (!alive.current) return;
      alive.current = false;
      if (saveTimer.current !== null) {
        window.clearTimeout(saveTimer.current);
        saveTimer.current = null;
        if (flush) persist();
      }
    },
    [persist],
  );

  useEffect(() => () => retire(true), [retire]);

  // flush when the tab goes away (tablet: app switch / reload)
  useEffect(() => {
    const flush = () => alive.current && persist();
    const h = () => document.visibilityState === "hidden" && flush();
    document.addEventListener("visibilitychange", h);
    window.addEventListener("pagehide", flush);
    return () => {
      document.removeEventListener("visibilitychange", h);
      window.removeEventListener("pagehide", flush);
    };
  }, [persist]);

  const initialData = useMemo(
    () =>
      board.load().then((s) => {
        if (s?.meta) meta.current = { ...BLANK, ...s.meta };
        s?.storedIds.forEach((id) => stored.current.add(id));
        return {
          elements: (s?.elements ?? []) as ExcalidrawElement[],
          files: (s?.files ?? {}) as BinaryFiles,
          appState: { viewBackgroundColor: "#ffffff" },
          scrollToContent: true,
        };
      }),
    [],
  );

  const onChange = useCallback(
    (elements: readonly ExcalidrawElement[], _app: AppState, files: BinaryFiles) => {
      if (!alive.current) return;
      latest.current = { elements, files };
      const v = getSceneVersion(elements) + Object.keys(files).length;
      status(elements);
      if (needFit.current && elements.length) {
        needFit.current = false;
        const bg = live(elements).find((e) => e.id === meta.current.bgId);
        if (bg) requestAnimationFrame(() => xapi.current?.scrollToContent(bg, { fitToViewport: true, viewportZoomFactor: 0.95, animate: false }));
      }
      if (v === lastVersion.current) return;
      lastVersion.current = v;
      schedule();
    },
    [schedule, status],
  );

  /** Write `scene` (+ its file) as the stored board and hand over to a fresh Board. */
  const replace = useCallback(
    async (elements: readonly ExcalidrawElement[], m: BoardMeta, file: BinaryFileData | null) => {
      retire(false);
      const keep = new Set(file ? [file.id as string] : []);
      await board.save({ elements, meta: m }, file ? [file] : [], keep).catch(() => undefined);
      onStatus({ mode: m.mode, slug: m.slug, empty: elements.length === 0, dirty: false });
      onRemount();
    },
    [onRemount, onStatus, retire],
  );

  const api = useMemo<BoardApi>(
    () => ({
      async setBackground(cap, mode) {
        if (!alive.current) return;
        const fileId = randomId() as FileId;
        const file: BinaryFileData = {
          id: fileId,
          dataURL: (await blobToDataURL(cap.blob)) as BinaryFileData["dataURL"],
          mimeType: "image/png",
          created: Date.now(),
        };
        if (!alive.current) return;
        const [img] = convertToExcalidrawElements([
          { type: "image", fileId, x: 0, y: 0, width: cap.width, height: cap.height, locked: true, status: "saved" },
        ]);
        await replace([img], { mode, bgId: img.id, slug: cap.slug, sentVersion: null }, file);
      },
      async reset() {
        if (!alive.current) return;
        await replace([], { ...BLANK }, null);
      },
      async exportPng() {
        const s = latest.current;
        if (!alive.current || !s) return null;
        const elements = live(s.elements);
        if (!elements.length) return null;
        // version BEFORE the (async) export: strokes added meanwhile stay dirty
        const version = getSceneVersion(elements);
        const files = s.files;
        const appState = { exportBackground: true, viewBackgroundColor: "#ffffff", exportWithDarkMode: false, exportScale: 1 };
        const bg = elements.find((e) => e.id === meta.current.bgId);
        let blob: Blob;
        if (bg) {
          // export = exactly the capture's bounds at 1×: a synthetic frame (not in
          // the scene) crops strokes that go outside the screenshot
          const [frame] = convertToExcalidrawElements([
            { type: "frame", children: [], x: bg.x, y: bg.y, width: bg.width, height: bg.height, name: "export" },
          ]);
          blob = await exportToBlob({
            elements,
            files,
            appState,
            exportingFrame: frame as ExcalidrawFrameLikeElement,
            mimeType: "image/png",
          });
        } else {
          blob = await exportToBlob({
            elements,
            files,
            appState: { ...appState, exportScale: 2 },
            exportPadding: PAD,
            mimeType: "image/png",
            // sketches: 2× for sharpness, capped at 4096 px on the long side
            getDimensions: (w: number, h: number) => {
              const k = Math.min(2, 4096 / Math.max(w, h));
              return { width: Math.round(w * k), height: Math.round(h * k), scale: k };
            },
          });
        }
        return { blob, version };
      },
      markSent(version) {
        if (!alive.current) {
          // left the module (or replaced the board) before the answer: record it
          // only if the stored scene is still the one that was sent
          board
            .updateMeta((m, els) => (getSceneVersion(els as ExcalidrawElement[]) === version ? { ...m, sentVersion: version } : m))
            .catch(() => undefined);
          return;
        }
        meta.current = { ...meta.current, sentVersion: version };
        persist();
        if (latest.current) status(latest.current.elements);
      },
    }),
    [persist, replace, status],
  );

  return (
    <div className="pizarra-ui absolute inset-0">
      <Excalidraw
        excalidrawAPI={(a) => {
          xapi.current = a;
          onReady(api);
        }}
        initialData={initialData}
        onChange={onChange}
        // light = no canvas invert filter / image pre-filter: the canvas shows
        // exactly what gets exported; the chrome is dark via pizarra.css
        theme="light"
        langCode="es-ES"
        name="pizarra"
        UIOptions={{
          canvasActions: {
            loadScene: false,
            saveToActiveFile: false,
            export: false,
            saveAsImage: false,
            toggleTheme: false,
            changeViewBackgroundColor: false,
          },
          tools: { image: false },
        }}
      />
    </div>
  );
}
