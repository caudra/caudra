import { resolve } from "node:path"
import tailwindcss from "@tailwindcss/vite"
import react from "@vitejs/plugin-react"
import { defineConfig } from "vite"

const DEBUG_SERVER = "http://127.0.0.1:22838"
const server = process.env.CAUDRA_SERVE_URL ?? DEBUG_SERVER

export default defineConfig({
  plugins: [react(), tailwindcss()],
  // No .env file feeds the bundle; build.rs also clears VITE_* variables.
  envDir: false,
  resolve: {
    alias: {
      "@": resolve(import.meta.dirname, "./src"),
    },
  },
  build: {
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
