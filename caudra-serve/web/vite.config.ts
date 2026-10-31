import { resolve } from "node:path"
import tailwindcss from "@tailwindcss/vite"
import react from "@vitejs/plugin-react"
import { build, defineConfig, type Plugin } from "vite"

const DEBUG_SERVER = "http://127.0.0.1:22838"
const server = process.env.CAUDRA_SERVE_URL ?? DEBUG_SERVER

function domFrame(): Plugin {
  return {
    name: "dom-frame-entry",
    apply: "build",
    async closeBundle() {
      await build({
        configFile: false,
        envDir: false,
        build: {
          emptyOutDir: false,
          lib: {
            entry: resolve(import.meta.dirname, "src/browser/dom-frame/replayer.ts"),
            name: "CaudraDomFrame",
            formats: ["iife"],
            fileName: () => "dom-frame/replayer.js"
          }
        }
      })
    }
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

export default defineConfig({
  plugins: [react(), tailwindcss(), sonnerStyles(), domFrame()],
  optimizeDeps: { exclude: ["sonner"] },
  // No .env file feeds the bundle; build.rs also clears VITE_* variables.
  envDir: false,
  resolve: {
    alias: {
      "@": resolve(import.meta.dirname, "./src"),
    },
  },
  build: {
    manifest: true,
    rolldownOptions: {
      output: {
        codeSplitting: {
          groups: [{ name: "zod-jitless", test: /[\\/]node_modules[\\/]zod[\\/]|[\\/]lib[\\/]zod-jitless\.ts$/ }]
        }
      }
    },
    // The server's CSP refuses data: URLs, so every asset stays a file.
    assetsInlineLimit: 0,
  },
  server: {
    proxy: {
      "/api": { target: server, ws: true },
      "/auth": { target: server },
    },
  },
})
