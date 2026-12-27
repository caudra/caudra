import { spawn, type ChildProcess } from "node:child_process"
import { chmod, mkdir, mkdtemp, writeFile, appendFile, rm } from "node:fs/promises"
import { homedir, networkInterfaces, tmpdir } from "node:os"
import { resolve, join } from "node:path"
import { once } from "node:events"
import { preview, type PreviewServer } from "vite"
import { chromium } from "@playwright/test"

import { LIVE_SERVICE } from "./live"
import { scriptedModel, SPARE_MODEL } from "./model"
import { LINK_VARIABLE, parseLink, startSlowLink } from "./slow-link"

const BINARY = process.env.CAUDRA_BIN ?? join(homedir(), "workspace/worktrees/caudra/orca/target/debug/caudra")
const ROOT = await mkdtemp(join(process.platform === "darwin" ? "/private/tmp" : tmpdir(), "web-e2e-"))
const NAMESPACE = "web-e2e"
const WEB = resolve(import.meta.dirname, "..")
const children = new Set<ChildProcess>()
const env: NodeJS.ProcessEnv = {
  PATH: process.env.PATH,
  HOME: join(ROOT, "home"),
  USER: process.env.USER,
  SHELL: "/bin/bash",
  LANG: "C.UTF-8",
  TMPDIR: ROOT,
  XDG_CONFIG_HOME: join(ROOT, "c"),
  XDG_STATE_HOME: join(ROOT, "s"),
  XDG_DATA_HOME: join(ROOT, "d"),
  XDG_CACHE_HOME: join(ROOT, "k"),
  CAUDRA_NAMESPACE: NAMESPACE,
  CAUDRA_MODELS_REFRESH: "0",
  CAUDRA_ENABLE_TELEMETRY: "0",
  CAUDRA_REMOTE_IMAGES_ALLOW_LOOPBACK: "1",
  /** Computers run on the debug build's in-memory backend, whose kernel downloads from nowhere. */
  CAUDRA_COMPUTERS_FAKE: "1",
  ...(LIVE_SERVICE ? {} : { CAUDRA_INTEGRATIONS_FIXTURES: resolve(import.meta.dirname, "fixtures/integrations") }),
  ...(process.env.CAUDRA_INTEGRATIONS_CA_FILE ? { CAUDRA_INTEGRATIONS_CA_FILE: process.env.CAUDRA_INTEGRATIONS_CA_FILE } : {}),
  NO_PROXY: "127.0.0.1,localhost",
}
const project = join(ROOT, "project")
for (const path of [env.HOME!, env.XDG_CONFIG_HOME!, env.XDG_STATE_HOME!, env.XDG_DATA_HOME!, env.XDG_CACHE_HOME!, project]) {
  await mkdir(path, { recursive: true, mode: 0o700 })
}
await chmod(ROOT, 0o700)
await writeFile(join(project, "fixture.txt"), "Hello from the local fixture.\n")
const config = join(env.XDG_CONFIG_HOME!, NAMESPACE)
await mkdir(config, { mode: 0o700 })
const model = scriptedModel((entry) => { void appendFile(join(ROOT, "model.jsonl"), JSON.stringify(entry) + "\n") })
const servers: PreviewServer[] = []
/** An address of this machine other than loopback, where the page is not a secure context. */
const LAN_ADDRESS = Object.values(networkInterfaces()).flat().find((entry) => entry?.family === "IPv4" && !entry.internal)?.address
/** The terminal sockets, which Vite matches before the rest of `/api`. */
const TERMINAL_SOCKETS = "^/api/n/[^/]+/terminals/\\d+/connect$"
const links: { close: () => Promise<void> }[] = []
/** The spec that runs new chats in session hosts, which only it turns on. */
const MANAGED_SPEC = "managed-sessions"
const MANAGED = process.argv.slice(2).some((arg) => arg.includes(MANAGED_SPEC))
/** Long enough for the server to stop its session hosts after Ctrl+C. */
const MANAGED_STOP_MS = 30_000
const STOP_MS = 5_000
/** Ctrl+C with no terminal to ask stops the server's session hosts with it, where SIGTERM leaves them running. */
const STOP_SIGNAL: NodeJS.Signals = MANAGED ? "SIGINT" : "SIGTERM"
const serveSection = [
  ...(LAN_ADDRESS ? [`allowed_hosts = ["${LAN_ADDRESS}"]`] : []),
  ...(MANAGED ? ["session_holders = true"] : []),
]

/** The server's origin for the page's terminal sockets: the server's own, or
 * a slow link to it when the environment asks for one. */
async function terminalOrigin(server: URL): Promise<string> {
  const link = process.env[LINK_VARIABLE]
  if (link === undefined) return server.origin
  const started = await startSlowLink(server, parseLink(link))
  links.push(started)
  console.log(`Terminal sockets go over a slow link: ${link}`)
  return started.origin
}

async function serveWeb(host: string, server: URL, terminals: string) {
  const web = await preview({
    root: WEB,
    preview: {
      host, port: 0,
      proxy: {
        [TERMINAL_SOCKETS]: { target: terminals, ws: true },
        "/api": { target: server.origin, ws: true },
        "/auth": { target: server.origin },
        "/apps/": { target: server.origin },
        "/remote-media/": { target: server.origin },
        "/mail/": { target: server.origin },
        "/f/": { target: server.origin, ws: true },
      },
      headers: { "Content-Security-Policy": "default-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'; script-src 'self' 'wasm-unsafe-eval'; img-src 'self' blob: data:; media-src 'self' blob:; style-src 'self' 'nonce-__CAUDRA_STYLE_NONCE__'" },
    },
  })
  servers.push(web)
  const address = web.httpServer.address()
  if (!address || typeof address === "string") throw new Error("Vite did not bind a TCP port")
  return `http://${host}:${address.port}`
}

function child(args: string[], options: { env: NodeJS.ProcessEnv; cwd: string }) {
  const process = spawn(args[0], args.slice(1), { ...options, stdio: ["ignore", "pipe", "pipe"] })
  children.add(process)
  process.once("close", () => children.delete(process))
  return process
}

function printedLink(process: ChildProcess): Promise<URL> {
  return new Promise((resolve, reject) => {
    let output = ""
    const timeout = setTimeout(() => reject(new Error("Caudra did not print a sign-in link within 60 seconds")), 60_000)
    process.on("error", (error) => { clearTimeout(timeout); reject(error) })
    process.stdout!.on("data", (chunk) => {
      output += chunk.toString()
      const link = output.match(/http:\/\/127\.0\.0\.1:\d+\/#code=[A-Za-z0-9_-]+/)
      if (link) { clearTimeout(timeout); resolve(new URL(link[0])) }
    })
    process.once("exit", (code) => { clearTimeout(timeout); reject(new Error(`Caudra exited before printing a sign-in link (${code}). See ${ROOT}/server.log`)) })
  })
}

async function cleanup() {
  await Promise.all([...children].map(async (process) => {
    if (!process.pid || process.exitCode !== null || process.signalCode !== null) return
    const exited = once(process, "exit")
    process.kill(STOP_SIGNAL)
    const force = setTimeout(() => process.kill("SIGKILL"), MANAGED ? MANAGED_STOP_MS : STOP_MS)
    await exited
    clearTimeout(force)
  }))
  await Promise.all(servers.map((server) => server.close()))
  await Promise.all(links.map((link) => link.close()))
  model.stop(true)
  await Promise.all([env.HOME!, env.XDG_CONFIG_HOME!, env.XDG_STATE_HOME!, env.XDG_DATA_HOME!, env.XDG_CACHE_HOME!, project]
    .map((path) => rm(path, { recursive: true, force: true })))
}
let stopping: Promise<void> | undefined
function stop() {
  return stopping ??= cleanup()
}
for (const signal of ["SIGTERM", "SIGINT"] as const) process.once(signal, () => { void stop().finally(() => process.exit(1)) })

try {
  await writeFile(join(config, "providers.toml"), `version = 1\n[scripted]\nprotocol = "openai"\nbase_url = "http://127.0.0.1:${model.port}/v1"\napi_key = "local-test-only"\ndiscover_models = false\n[[scripted.models]]\nid = "scripted"\ncontext_window = 128000\nmax_output_tokens = 4096\nsupports_thinking = true\nsupports_vision = true\n[[scripted.models]]\nid = "${SPARE_MODEL}"\ncontext_window = 128000\nmax_output_tokens = 4096\n`)
  await writeFile(join(config, "caudra.toml"), `version = 11\n[provider]\ndefault_model = "scripted/scripted"\nallowed_models = ["scripted/*"]\n[models]\nrefresh = false\n[telemetry]\nenabled = false\n[ui]\ndefault_mode = "build"\n[browser]\nexecutable = ${JSON.stringify(process.env.CAUDRA_E2E_BROWSER_EXECUTABLE ?? chromium.executablePath())}\nallow_unsandboxed = true\n${serveSection.length > 0 ? `[serve]\n${serveSection.join("\n")}\n` : ""}`)
  const server = child([BINARY, "serve", "--port", "0", "--yolo"], { env, cwd: env.HOME! })
  server.stderr!.on("data", (chunk) => { void appendFile(join(ROOT, "server.log"), chunk) })
  const login = await printedLink(server)
  process.env.CAUDRA_SERVE_URL = login.origin
  const terminals = await terminalOrigin(login)
  const origin = await serveWeb("127.0.0.1", login, terminals)
  const insecureOrigin = LAN_ADDRESS ? await serveWeb(LAN_ADDRESS, login, terminals) : null
  const runtime = join(ROOT, "runtime.json")
  await writeFile(runtime, JSON.stringify({ binary: BINARY, env, project, origin, insecureOrigin, modelOrigin: `http://127.0.0.1:${model.port}` }), { mode: 0o600 })
  console.log(`Web e2e artifacts: ${ROOT}`)
  const tests = child([process.execPath, "x", "--no-install", "playwright", "test", ...process.argv.slice(2)], {
    cwd: WEB,
    env: { ...process.env, E2E_RUNTIME: runtime, E2E_ARTIFACTS: ROOT, E2E_ORIGIN: origin },
  })
  tests.stdout!.pipe(process.stdout)
  tests.stderr!.pipe(process.stderr)
  const [code] = await once(tests, "exit")
  process.exitCode = code ?? 1
} finally {
  await stop()
}
