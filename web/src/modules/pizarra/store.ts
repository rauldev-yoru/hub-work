/**
 * Local persistence of the board (IndexedDB: captures are MBs, too big for
 * localStorage), so a reload, leaving the module or a failed send loses nothing.
 *
 * - store `board`, key `current`: `{ elements, meta }` (small; rewritten on every
 *   debounced save)
 * - store `files`, key = Excalidraw fileId: the image data (a capture is ~4 MB
 *   of dataURL), written ONCE; every save prunes files the scene no longer
 *   references, so the DB holds at most the current scene's images.
 */
export interface Scene {
  elements: readonly unknown[];
  meta: BoardMeta;
}
export interface Loaded extends Scene {
  /** fileId → Excalidraw BinaryFileData */
  files: Record<string, unknown>;
  /** ids already in the `files` store (not to be written again) */
  storedIds: string[];
}
export interface BoardMeta {
  mode: "blanco" | "monitor" | "ventana";
  /** id of the locked background image element (capture), if any */
  bgId: string | null;
  slug: string;
  /** scene version (live elements) at the last successful send (dirty = differs) */
  sentVersion: number | null;
}

const DB = "hub-pizarra";
const BOARD = "board";
const FILES = "files";
const KEY = "current";

function open(): Promise<IDBDatabase> {
  return new Promise((res, rej) => {
    const r = indexedDB.open(DB, 2);
    r.onupgradeneeded = () => {
      const db = r.result;
      if (!db.objectStoreNames.contains(BOARD)) db.createObjectStore(BOARD);
      if (!db.objectStoreNames.contains(FILES)) db.createObjectStore(FILES);
    };
    r.onsuccess = () => res(r.result);
    r.onerror = () => rej(r.error);
  });
}

/** One transaction over both stores; resolves on commit. Calls are queued so
 * saves land in call order (each opens the DB asynchronously). */
let queue: Promise<unknown> = Promise.resolve();
function tx<T>(mode: IDBTransactionMode, f: (board: IDBObjectStore, files: IDBObjectStore) => () => T): Promise<T> {
  const run = queue.then(() => txNow(mode, f));
  queue = run.catch(() => undefined);
  return run;
}

async function txNow<T>(mode: IDBTransactionMode, f: (board: IDBObjectStore, files: IDBObjectStore) => () => T): Promise<T> {
  const db = await open();
  try {
    return await new Promise<T>((res, rej) => {
      const t = db.transaction([BOARD, FILES], mode);
      const result = f(t.objectStore(BOARD), t.objectStore(FILES));
      t.oncomplete = () => res(result());
      t.onerror = () => rej(t.error);
      t.onabort = () => rej(t.error);
    });
  } finally {
    db.close();
  }
}

type Stored = Scene & { files?: Record<string, unknown> };

export const board = {
  /** Scene + the files it references (v1 records kept their files inline). */
  load: () =>
    tx<Loaded | undefined>("readonly", (b, f) => {
      let out: Loaded | undefined;
      const q = b.get(KEY);
      q.onsuccess = () => {
        const v = q.result as Stored | undefined;
        if (!v) return;
        out = { elements: v.elements, meta: v.meta, files: { ...(v.files ?? {}) }, storedIds: [] };
        const ids = new Set(
          (v.elements as { type?: string; fileId?: string; isDeleted?: boolean }[]).flatMap((e) =>
            e.type === "image" && e.fileId && !e.isDeleted ? [e.fileId] : [],
          ),
        );
        for (const id of ids) {
          const g = f.get(id);
          g.onsuccess = () => {
            if (!g.result || !out) return;
            out.files[id] = g.result;
            out.storedIds.push(id);
          };
        }
      };
      return () => out;
    }).catch(() => undefined),

  /**
   * Save the scene, write `newFiles` (not stored yet) and delete every stored
   * file whose id is not in `keep`.
   */
  save: (scene: Scene, newFiles: { id: string }[], keep: Set<string>) =>
    tx("readwrite", (b, f) => {
      b.put({ elements: scene.elements, meta: scene.meta }, KEY);
      for (const file of newFiles) f.put(file, file.id);
      const k = f.getAllKeys();
      k.onsuccess = () => k.result.forEach((id) => !keep.has(String(id)) && f.delete(id));
      return () => undefined;
    }),

  /** Update only the meta of the stored scene (used when the Board is gone). */
  updateMeta: (fn: (meta: BoardMeta, elements: readonly unknown[]) => BoardMeta) =>
    tx("readwrite", (b) => {
      const q = b.get(KEY);
      q.onsuccess = () => {
        const v = q.result as Stored | undefined;
        if (v) b.put({ ...v, meta: fn(v.meta, v.elements) }, KEY);
      };
      return () => undefined;
    }),
};
