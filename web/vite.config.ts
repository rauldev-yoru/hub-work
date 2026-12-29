import { cpSync, createReadStream, existsSync, statSync } from "node:fs";
import { join, normalize, resolve } from "node:path";
import { defineConfig, type Plugin } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

const FONTS = resolve(__dirname, "node_modules/@excalidraw/excalidraw/dist/prod/fonts");

/**
 * Self-host ALL of Excalidraw's fonts (incl. Xiaolai, CJK ~13 MB) under
 * /excalidraw/fonts/ — Pizarra sets EXCALIDRAW_ASSET_PATH = "/excalidraw/" — so
 * the tailnet-only app never requests them from a CDN: copied into dist on
 * build, served from node_modules by the dev server.
 */
function excalidrawFonts(): Plugin {
  return {
    name: "excalidraw-fonts",
    configureServer(server) {
      server.middlewares.use("/excalidraw/fonts", (req, res, next) => {
        const rel = normalize(decodeURIComponent((req.url ?? "/").split("?")[0]));
        const file = join(FONTS, rel);
        if (!file.startsWith(FONTS) || !existsSync(file) || !statSync(file).isFile()) return next();
        res.setHeader("content-type", file.endsWith(".woff2") ? "font/woff2" : "application/octet-stream");
        createReadStream(file).pipe(res);
      });
    },
    closeBundle() {
      if (existsSync(FONTS)) cpSync(FONTS, resolve(__dirname, "dist/excalidraw/fonts"), { recursive: true });
    },
  };
}

export default defineConfig({
  plugins: [react(), tailwindcss(), excalidrawFonts()],
  build: { outDir: "dist", emptyOutDir: true },
  // changeOrigin: hub-server only accepts known Host names (loopback:8795 by default)
  server: { proxy: { "/api": { target: "http://127.0.0.1:8795", changeOrigin: true } } },
});
