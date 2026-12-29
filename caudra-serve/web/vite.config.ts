import { createHash } from "node:crypto"
import { existsSync, readdirSync, readFileSync } from "node:fs"
import { createRequire } from "node:module"
import { join, resolve } from "node:path"
import tailwindcss from "@tailwindcss/vite"
import babel from "@rolldown/plugin-babel"
import react, { reactCompilerPreset } from "@vitejs/plugin-react"
import { build, defineConfig, type Plugin } from "vite"

import { DRAWING_FONT_FOLDERS, LIBERATION_FOLDER } from "./src/media/drawing-fonts.ts"
import { excalidrawLockdown } from "./scripts/excalidraw-lockdown.ts"
import { ironcalcEditStart } from "./scripts/ironcalc-edit-start.ts"
import { ENGINE_QUERY, engineFactory, engineId, sharedModule } from "./scripts/ironcalc-engine.ts"

const DEBUG_SERVER = "http://127.0.0.1:22838"
const require = createRequire(import.meta.url)
const APP_FRAME_DIR = "app-frame"
const APP_FRAME_VIRTUAL = "virtual:app-frame"
/** The app's compiled UI, which the frame document's import map names and the mount imports. */
const APP_ENTRY = "@caudra/app-entry"
/** Each bare specifier an app may import, by the frame build's entry that serves it. */
const APP_FRAME_IMPORTS = { react: "react", "react/jsx-runtime": "jsx-runtime", "react-dom/client": "react-dom-client", "@caudra/app-ui": "app-ui" }
const PACKAGE_FONTS = resolve(import.meta.dirname, "node_modules/@excalidraw/excalidraw/dist/prod/fonts")
const LIBERATION_FONTS = resolve(import.meta.dirname, "fonts", LIBERATION_FOLDER)
const FONT_EXTENSION = ".woff2"
const FONT_TYPE = "font/woff2"
/** Hex digits of the fonts' digest in their folder's name, which changes whenever a font does, as
 * every file under `assets/` is cached for a year. */
const FONT_DIGEST_LENGTH = 8
const server = process.env.CAUDRA_SERVE_URL ?? DEBUG_SERVER
const XTERM_STYLE_ATTRIBUTE = 'setAttribute("style",`${t.getAttribute("style")||""}${e};`)'
const XTERM_STYLE_PROPERTY = "style.cssText+=`${e};`"
/** The workspace manifest, whose `[workspace.package]` version every crate
 * and this bundle carry. */
const WORKSPACE_MANIFEST = resolve(import.meta.dirname, "../../Cargo.toml")
const alias = {
  "@": resolve(import.meta.dirname, "client/src"),
  "#web": resolve(import.meta.dirname, "src"),
  // The drawing editor turns no Mermaid code into shapes.
  "@excalidraw/mermaid-to-excalidraw": resolve(import.meta.dirname, "src/media/no-mermaid.ts"),
}
const WORKSPACE_VERSION = /^\[workspace\.package\][^[]*?^version\s*=\s*"([^"]+)"/m
/** The image addon's tile columns in `draw` and `extractTile`, counted on the
 * picture rescaled to the current cell size, and the same counted on the
 * picture as stored, as the tile ids are. */
const IRONCALC_GLUE = /[\\/]@ironcalc[\\/]wasm[\\/]wasm\.js$/
const IMAGE_TILE_COLUMNS: [string, string][] = [
  ["h=Math.ceil(c.width/o)", "h=Math.ceil(t.orig.width/t.origCellSize.width)"],
  ["o=Math.ceil(A.width/s)", "o=Math.ceil(t.orig.width/t.origCellSize.width)"],
]

function standalone(name: string, entry: string, file: string): Plugin {
  let outDir: string
  return {
    name: file,
    apply: "build",
    configResolved(config) { outDir = resolve(config.root, config.build.outDir) },
    async closeBundle() {
      await build({
        configFile: false,
        envDir: false,
        publicDir: false,
        resolve: { alias },
        build: {
          outDir,
          emptyOutDir: false,
          lib: {
            entry: resolve(import.meta.dirname, entry),
            name,
            formats: ["iife"],
            fileName: () => file,
          }
        }
      })
    }
  }
}

/** The modules an app frame's import map names, each built as an entry of its own so one copy of
 * React serves the app, the kit and the mount. React is CommonJS, so its names are listed. */
function appFrameEntries(): Plugin {
  const react = Object.keys(require("react") as object).filter((name) => name !== "default" && !name.startsWith("_"))
  const sources: Record<string, string> = {
    react: `import React from "react"; export default React; export const { ${react.join(", ")} } = React`,
    "jsx-runtime": `export { jsx, jsxs, Fragment } from "react/jsx-runtime"`,
    "react-dom-client": `export { createRoot, hydrateRoot } from "react-dom/client"`,
  }
  return {
    name: "app-frame-entries",
    resolveId: (id) => (id.startsWith(APP_FRAME_VIRTUAL) ? `\0${id}` : undefined),
    load: (id) => (id.startsWith(`\0${APP_FRAME_VIRTUAL}/`) ? sources[id.slice(APP_FRAME_VIRTUAL.length + 2)] : undefined),
    generateBundle(_, bundle) {
      const files = Object.values(bundle)
      const entry = (name: string) => {
        const chunk = files.find((file) => file.type === "chunk" && file.isEntry && file.name === name)
        if (!chunk) this.error(`The app frame build emitted no ${name} entry`)
        return chunk.fileName
      }
      const manifest = {
        imports: Object.fromEntries(Object.entries(APP_FRAME_IMPORTS).map(([specifier, name]) => [specifier, entry(name)])),
        mount: entry("mount"),
        styles: files.filter((file) => file.type === "asset" && file.fileName.endsWith(".css")).map((file) => file.fileName),
        /** Every file serve may hand the frame, shared chunks included. */
        files: files.map((file) => file.fileName),
      }
      if (manifest.styles.length === 0) this.error("The app frame build emitted no stylesheet")
      const nested = manifest.files.filter((file) => file.includes("/"))
      if (nested.length > 0) this.error(`The app frame build emitted files outside its folder: ${nested.join(", ")}`)
      this.emitFile({ type: "asset", fileName: "manifest.json", source: JSON.stringify(manifest, null, 2) })
    },
  }
}

/** The runtime an app's UI runs on in its frame, in the build's `app-frame/` with the `manifest.json` that serve reads. */
function appFrame(): Plugin {
  let outDir: string
  return {
    name: "app-frame",
    apply: "build",
    configResolved(config) { outDir = resolve(config.root, config.build.outDir, APP_FRAME_DIR) },
    async closeBundle() {
      const virtual = (name: string) => `${APP_FRAME_VIRTUAL}/${name}`
      await build({
        configFile: false,
        envDir: false,
        publicDir: false,
        logLevel: "warn",
        resolve: { alias },
        plugins: [react(), tailwindcss(), appFrameEntries()],
        build: {
          outDir,
          emptyOutDir: true,
          target: "es2022",
          modulePreload: false,
          assetsInlineLimit: 0,
          rolldownOptions: {
            input: {
              react: virtual("react"),
              "jsx-runtime": virtual("jsx-runtime"),
              "react-dom-client": virtual("react-dom-client"),
              "app-ui": resolve(import.meta.dirname, "src/app-frame/kit.tsx"),
              mount: resolve(import.meta.dirname, "src/app-frame/mount.tsx"),
            },
            external: [APP_ENTRY],
            preserveEntrySignatures: "strict",
            output: { entryFileNames: "[name]-[hash].js", chunkFileNames: "[name]-[hash].js", assetFileNames: "[name]-[hash][extname]" },
          },
        },
      })
    },
  }
}

function sonnerStyles(): Plugin {
  return {
    name: "sonner-external-styles",
    enforce: "pre",
    transform(code, id) {
      if (!/\/sonner\/dist\/index\.(mjs|js)$/.test(id)) return
      // Its published CSS is imported by index.css; the duplicate style tag violates CSP.
      return code.replace(/^__insertCSS\(.+\);?$/m, "")
    },
  }
}

function xtermCssomColours(): Plugin {
  return {
    name: "xterm-cssom-colours",
    enforce: "pre",
    transform(code, id) {
      if (!/\/@xterm\/xterm\/lib\/xterm\.mjs$/.test(id)) return
      // CSP drops style attributes, so the DOM renderer's 24-bit colours go through the CSSOM.
      if (!code.includes(XTERM_STYLE_ATTRIBUTE)) this.error("xterm's DOM renderer no longer sets colours as expected")
      return code.replace(XTERM_STYLE_ATTRIBUTE, XTERM_STYLE_PROPERTY)
    },
  }
}

function imageTiles(): Plugin {
  return {
    name: "xterm-image-tiles",
    enforce: "pre",
    transform(code, id) {
      if (!/\/@xterm\/addon-image\/lib\/addon-image\.mjs$/.test(id)) return
      // Once the cell size changes, as when WebGL falls back to the DOM renderer, a rescaled picture
      // can span one more column than it was stored with, and every later row of tiles lands askew.
      return IMAGE_TILE_COLUMNS.reduce((patched, [counted, stored]) => {
        if (!patched.includes(counted)) this.error("xterm's image addon no longer maps tiles as expected")
        return patched.replace(counted, stored)
      }, code)
    },
  }
}

/** Serves the fonts drawings render with from one folder whose name carries their digest.
 * `__DRAWING_ASSETS__` names the folder, and the package reads the fonts from its `fonts/`. */
function drawingFonts(): Plugin {
  const fonts = new Map(DRAWING_FONT_FOLDERS.flatMap((folder) => {
    const source = folder === LIBERATION_FOLDER ? LIBERATION_FONTS : join(PACKAGE_FONTS, folder)
    return readdirSync(source).filter((name) => name.endsWith(FONT_EXTENSION)).map((name): [string, string] => {
      if (source === LIBERATION_FONTS && !existsSync(join(PACKAGE_FONTS, folder, name)))
        throw new Error(`${join(source, name)} stands in for fonts/${folder}/${name}, which the Excalidraw package no longer has`)
      return [`fonts/${folder}/${name}`, join(source, name)]
    })
  }))
  const digest = createHash("sha256")
  for (const [name, path] of [...fonts].sort()) digest.update(`${name}\0`).update(readFileSync(path))
  const base = `/assets/excalidraw-${digest.digest("hex").slice(0, FONT_DIGEST_LENGTH)}/`
  return {
    name: "drawing-fonts",
    config: () => ({ define: { __DRAWING_ASSETS__: JSON.stringify(base) } }),
    configureServer(server) {
      server.middlewares.use((req, res, next) => {
        const path = req.url?.startsWith(base) ? fonts.get(decodeURIComponent(req.url.slice(base.length).split("?")[0])) : undefined
        if (!path) return next()
        res.setHeader("Content-Type", FONT_TYPE)
        res.end(readFileSync(path))
      })
    },
    generateBundle() {
      for (const [name, path] of fonts) this.emitFile({ type: "asset", fileName: `${base.slice(1)}${name}`, source: readFileSync(path) })
    },
  }
}

function ironcalcEngines(): Plugin {
  return {
    name: "ironcalc-engines",
    enforce: "pre",
    async resolveId(source, importer) {
      const { file, factory } = engineId(source)
      if (!factory) return
      const glue = await this.resolve(file, importer, { skipSelf: true })
      const path = glue && engineId(glue.id).file
      return path && IRONCALC_GLUE.test(path) ? `${path}${ENGINE_QUERY}` : undefined
    },
    load(id) {
      const { file, factory } = engineId(id)
      if (factory && IRONCALC_GLUE.test(file)) return engineFactory(readFileSync(file, "utf8"))
    },
    transform(code, id) {
      const { file, factory } = engineId(id)
      if (factory || !IRONCALC_GLUE.test(file)) return
      // A trap leaves a wasm instance unfit to call, so each workbook view gets an engine of its own
      // from the factory, and IronCalc's workbook calls its free functions on one more.
      return sharedModule(code, `./wasm.js${ENGINE_QUERY}`)
    },
  }
}

function workspaceVersion(): string {
  const version = WORKSPACE_VERSION.exec(readFileSync(WORKSPACE_MANIFEST, "utf8"))?.[1]
  if (version === undefined) throw new Error(`${WORKSPACE_MANIFEST} names no [workspace.package] version`)
  return version
}

export default defineConfig({
  define: { __CAUDRA_VERSION__: JSON.stringify(workspaceVersion()) },
  plugins: [react(), babel({ presets: [reactCompilerPreset()] }), tailwindcss(), sonnerStyles(), xtermCssomColours(), imageTiles(), { ...excalidrawLockdown({ required: true }), enforce: "pre" }, drawingFonts(), ironcalcEngines(), { ...ironcalcEditStart({ required: true }), enforce: "pre" },
    standalone("CaudraDomFrame", "src/browser/dom-frame/replayer.ts", "dom-frame/replayer.js"),
    standalone("CaudraNotifications", "src/push/sw.ts", "sw.js"), appFrame(), {
    name: "root-service-worker",
    configureServer(server) {
      server.middlewares.use((req, _res, next) => {
        if (req.url === "/sw.js") req.url = "/src/push/sw.ts"
        next()
      })
    },
  }],
  optimizeDeps: {
    exclude: ["sonner", "@xterm/xterm", "@xterm/addon-image", "@ironcalc/wasm"],
    rolldownOptions: { plugins: [excalidrawLockdown(), ironcalcEditStart()] },
  },
  // No .env file feeds the bundle; build.rs also clears VITE_* variables.
  envDir: false,
  resolve: { alias },
  worker: { format: "es", plugins: () => [ironcalcEngines()] },
  build: {
    manifest: true,
    rolldownOptions: {
      // The print page drawing exports load in a browser of their own, outside the chat's bundle.
      input: { main: resolve(import.meta.dirname, "index.html"), print: resolve(import.meta.dirname, "drawing-print.html") },
      output: {
        codeSplitting: {
          groups: [{ name: "zod-jitless", test: /[\\/]node_modules[\\/]zod[\\/]|[\\/]lib[\\/]zod-jitless\.ts$/ }]
        }
      }
    },
    // The server's CSP refuses data: URLs, so every asset stays a file.
    assetsInlineLimit: 0,
    // scripts/check-bundle.ts budgets what the chat loads first; language grammars, sheets and the terminal load on demand.
    chunkSizeWarningLimit: 2048,
  },
  server: {
    proxy: {
      "/api": { target: server, ws: true },
      "/auth": { target: server },
      "/apps/": { target: server },
      "/remote-media/": { target: server },
      "/mail/": { target: server },
      "/f/": { target: server, ws: true },
    },
  },
})
