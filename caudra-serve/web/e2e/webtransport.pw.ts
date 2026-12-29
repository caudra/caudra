import { chromium, expect, test, type Page } from "./test"
import { spawn, type ChildProcess } from "node:child_process"
import { createHash } from "node:crypto"
import { once } from "node:events"
import { access, appendFile, copyFile, mkdir, mkdtemp, readdir, readFile, writeFile } from "node:fs/promises"
import { dirname, join } from "node:path"
import { connect } from "node:tls"

import { HTTP3_META, HTTP3_OFFERED } from "../client/src/transport/socket"
import { startSession } from "./actions"
import { SMOKE_PROMPT, SMOKE_REPLY } from "./model"

/** The relay the specs run, from `cargo build -p caudra-relay --example e2e-relay`. */
const RELAY_VARIABLE = "CAUDRA_E2E_RELAY"
const RELAY_NAME = "e2e-relay"
const ONE_PORT_FLAG = "--one-port"
const DEVICE_ZONE = "d.test"
const HTTPS_PORT = 443
const SERVE_RECORD = "serve.json"
const FIXTURE = "fixture.txt"
const MARKER = "terminal-marker.txt"
const SERVER_LOG = "server.log"
const ONLINE_TIMEOUT = 60_000
const REPLY_TIMEOUT = 40_000
const STOP_TIMEOUT = 5_000
const POLL_MS = 250
const LOGIN_LINK = /http:\/\/127\.0\.0\.1:\d+\/#code=[A-Za-z0-9_-]+/

interface Runtime {
  binary: string
  env: NodeJS.ProcessEnv
  project: string
}

interface Relay {
  process: ChildProcess
  addr: string
  udp_addr: string
  relay_url: string
  root_pem: string
}

interface Server {
  process: ChildProcess
  project: string
  secret: string
  origin: string
}

interface ConnectStatus {
  state: string
  host: string | null
  certificate_valid_until: number | null
  http3: string | null
}

const children: ChildProcess[] = []

test.afterEach(async () => {
  await Promise.all(children.splice(0).map(stop))
})

async function stop(process: ChildProcess) {
  if (!process.pid || process.exitCode !== null || process.signalCode !== null) return
  const exited = once(process, "exit")
  process.kill("SIGTERM")
  const force = setTimeout(() => process.kill("SIGKILL"), STOP_TIMEOUT)
  await exited
  clearTimeout(force)
}

function child(command: string, args: string[], options: { env: NodeJS.ProcessEnv; cwd: string }): ChildProcess {
  const process = spawn(command, args, { ...options, stdio: ["ignore", "pipe", "pipe"] })
  children.push(process)
  return process
}

/** Resolves with the first match of `pattern` the process prints on stdout. */
function printed(process: ChildProcess, pattern: RegExp, what: string): Promise<string> {
  return new Promise((resolve, reject) => {
    let output = ""
    const timeout = setTimeout(() => reject(new Error(`${what} printed nothing within ${ONLINE_TIMEOUT} ms: ${output}`)), ONLINE_TIMEOUT)
    process.stdout!.on("data", (chunk) => {
      output += chunk.toString()
      const match = output.match(pattern)
      if (match) { clearTimeout(timeout); resolve(match[0]) }
    })
    process.once("exit", (code) => { clearTimeout(timeout); reject(new Error(`${what} exited (${code}): ${output}`)) })
  })
}

/** A directory of its own under the run's artifacts, whose path is short
 * enough for the server's socket. */
function artifacts(name: string): Promise<string> {
  return mkdtemp(join(process.env.E2E_ARTIFACTS!, `${name}-`))
}

async function relayBinary(runtime: Runtime): Promise<string> {
  const candidates = [process.env[RELAY_VARIABLE], join(dirname(runtime.binary), RELAY_NAME), join(dirname(runtime.binary), "examples", RELAY_NAME)]
  for (const candidate of candidates) {
    if (candidate && await access(candidate).then(() => true, () => false)) return candidate
  }
  throw new Error(`No ${RELAY_NAME} beside ${runtime.binary}. Build it with \`cargo build -p caudra-relay --example ${RELAY_NAME}\`, or name it in ${RELAY_VARIABLE}.`)
}

/** A relay of the spec's own: on one port for TCP and QUIC, or with its QUIC
 * where no browser reaches it. */
async function startRelay(runtime: Runtime, dir: string, onePort: boolean): Promise<Relay> {
  const process = child(await relayBinary(runtime), onePort ? [ONE_PORT_FLAG] : [], { env: runtime.env, cwd: dir })
  process.stderr!.on("data", (chunk) => { void appendFile(join(dir, "relay.log"), chunk) })
  return { process, ...JSON.parse(await printed(process, /^\{.*\}$/m, "The relay")) }
}

async function serveRecord(stateHome: string): Promise<{ secret: string }> {
  const files = await readdir(stateHome, { recursive: true })
  const record = files.find((file) => file.endsWith(SERVE_RECORD))
  if (!record) throw new Error(`No ${SERVE_RECORD} under ${stateHome}`)
  return JSON.parse(await readFile(join(stateHome, record), "utf8"))
}

/** A Caudra with state of its own, online through `relay` with HTTP/3 on. */
async function startServer(runtime: Runtime, dir: string, relay: Relay): Promise<Server> {
  const env: NodeJS.ProcessEnv = {
    ...runtime.env,
    HOME: join(dir, "home"),
    TMPDIR: dir,
    XDG_CONFIG_HOME: join(dir, "c"),
    XDG_STATE_HOME: join(dir, "s"),
    XDG_DATA_HOME: join(dir, "d"),
    XDG_CACHE_HOME: join(dir, "k"),
    CAUDRA_CONNECT_CA_FILE: join(dir, "relay-root.pem"),
    CAUDRA_CONNECT_RELAY_ADDRESS: relay.addr,
    CAUDRA_CONNECT_RELAY_UDP_ADDRESS: relay.udp_addr,
  }
  const config = join(env.XDG_CONFIG_HOME!, env.CAUDRA_NAMESPACE!)
  const project = join(dir, "project")
  for (const path of [env.HOME!, env.XDG_STATE_HOME!, env.XDG_DATA_HOME!, env.XDG_CACHE_HOME!, config, project]) {
    await mkdir(path, { recursive: true, mode: 0o700 })
  }
  await writeFile(env.CAUDRA_CONNECT_CA_FILE!, relay.root_pem)
  await copyFile(join(runtime.env.XDG_CONFIG_HOME!, runtime.env.CAUDRA_NAMESPACE!, "providers.toml"), join(config, "providers.toml"))
  await writeFile(join(config, "caudra.toml"), `version = 7\n[provider]\ndefault_model = "scripted/scripted"\nallowed_models = ["scripted/*"]\n[models]\nrefresh = false\n[telemetry]\nenabled = false\n[ui]\ndefault_mode = "build"\n[connect]\nenabled = true\nrelay = "${relay.relay_url}"\ndevice_zone = "${DEVICE_ZONE}"\nhttp3 = true\n`)
  await copyFile(join(runtime.project, FIXTURE), join(project, FIXTURE))
  const process = child(runtime.binary, ["serve", "--port", "0", "--yolo"], { env, cwd: project })
  process.stderr!.on("data", (chunk) => { void appendFile(join(dir, SERVER_LOG), chunk) })
  const origin = new URL(await printed(process, LOGIN_LINK, "Caudra")).origin
  const { secret } = await serveRecord(env.XDG_STATE_HOME!)
  return { process, project, secret, origin }
}

/** The connect host once the server is online there with HTTP/3 on. */
async function onlineHost(server: Server): Promise<string> {
  const seen: { host?: string | null } = {}
  await expect.poll(async () => {
    const response = await fetch(`${server.origin}/api/connect`, { headers: { Authorization: `Bearer ${server.secret}` } })
    const status = await response.json() as ConnectStatus
    seen.host = status.host
    return status.state === "online" && status.certificate_valid_until !== null && status.http3 === "on"
  }, { timeout: ONLINE_TIMEOUT, intervals: [POLL_MS] }).toBe(true)
  return seen.host!
}

async function signInLink(server: Server, host: string): Promise<string> {
  const response = await fetch(`${server.origin}/api/login-code`, { method: "POST", headers: { Authorization: `Bearer ${server.secret}` } })
  const { code } = await response.json() as { code: string }
  return `https://${host}/#code=${code}`
}

/** The SHA-256 of the key the device's certificate certifies, which the
 * browser trusts in place of the relay's test root. */
function certificateKey(relay: Relay, host: string): Promise<string> {
  const [address, port] = relay.addr.split(":")
  return new Promise((resolve, reject) => {
    const socket = connect({ host: address, port: Number(port), servername: host, rejectUnauthorized: false }, () => {
      const key = socket.getPeerX509Certificate()!.publicKey.export({ type: "spki", format: "der" })
      socket.end()
      resolve(createHash("sha256").update(key).digest("base64"))
    })
    socket.once("error", reject)
  })
}

/** Chats and runs a terminal command on the server, through the page at its
 * connect host, and answers the URLs of the WebSockets the page opened. */
async function chatAndTerminal(page: Page, server: Server, link: string, marker: string): Promise<string[]> {
  const sockets: string[] = []
  page.on("websocket", (socket) => sockets.push(socket.url()))
  await page.goto(link)
  await expect(page.locator(`meta[name="${HTTP3_META}"]`)).toHaveAttribute("content", HTTP3_OFFERED)
  await startSession(page, server.project)
  const input = page.getByTestId("prompt")
  await input.fill(SMOKE_PROMPT)
  await input.press("Enter")
  await expect(page.getByTestId("agent-message").filter({ hasText: SMOKE_REPLY })).toBeVisible({ timeout: REPLY_TIMEOUT })

  await page.getByRole("button", { name: "New tab", exact: true }).click()
  await page.getByTestId("new-terminal").click()
  await expect(page.locator(".xterm-helper-textarea")).toBeFocused()
  const written = join(server.project, MARKER)
  await page.keyboard.type(`echo ${marker} > ${written}`)
  await page.keyboard.press("Enter")
  await expect.poll(() => readFile(written, "utf8").catch(() => ""), { timeout: REPLY_TIMEOUT }).toBe(`${marker}\n`)
  await page.getByTestId("close-terminal").click()
  return sockets
}

test.describe("sockets through a connect host", () => {
  test.beforeEach(({}, info) => {
    test.skip(info.project.name !== "desktop", "The transport is the same on every viewport.")
    test.setTimeout(180_000)
  })

  test("chat and a terminal run over WebTransport where the browser reaches QUIC", async ({ watchCrashes }) => {
    const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
    const dir = await artifacts("quic")
    const relay = await startRelay(runtime, dir, true)
    const server = await startServer(runtime, dir, relay)
    const host = await onlineHost(server)
    const port = relay.addr.split(":")[1]
    const browser = await chromium.launch({
      args: [
        `--host-resolver-rules=MAP *.${DEVICE_ZONE} 127.0.0.1:${port}`,
        `--origin-to-force-quic-on=${host}:${HTTPS_PORT}`,
        `--ignore-certificate-errors-spki-list=${await certificateKey(relay, host)}`,
      ],
    })
    watchCrashes(browser)
    try {
      const page = await browser.newPage()
      const sockets = await chatAndTerminal(page, server, await signInLink(server, host), "over-webtransport")

      expect(await page.evaluate(() => (performance.getEntriesByType("navigation")[0] as PerformanceNavigationTiming).nextHopProtocol)).toBe("h3")
      expect(sockets).toEqual([])
    } finally {
      await browser.close()
    }
  })

  test("chat and a terminal fall back to WebSockets where the browser's QUIC reaches nothing", async ({ watchCrashes }) => {
    const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
    const dir = await artifacts("fallback")
    const relay = await startRelay(runtime, dir, false)
    const server = await startServer(runtime, dir, relay)
    const host = await onlineHost(server)
    const port = relay.addr.split(":")[1]
    const browser = await chromium.launch({
      args: [
        `--host-resolver-rules=MAP *.${DEVICE_ZONE} 127.0.0.1:${port}`,
        `--ignore-certificate-errors-spki-list=${await certificateKey(relay, host)}`,
      ],
    })
    watchCrashes(browser)
    try {
      const page = await browser.newPage()
      const sockets = await chatAndTerminal(page, server, await signInLink(server, host), "over-websocket")

      expect(sockets.some((url) => url.startsWith(`wss://${host}/api/acp`))).toBe(true)
      expect(sockets.some((url) => url.includes("/terminals/"))).toBe(true)
    } finally {
      await browser.close()
    }
  })
})
