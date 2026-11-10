import { execFile, spawn, type ChildProcess } from "node:child_process"
import { once } from "node:events"
import { copyFile, mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"
import { expect, test } from "@playwright/test"

import { lastLogged, loggedSince } from "./actions"
import { instanceKey } from "../src/nodes/routing"
import { IMAGE_PROMPT, IMAGE_REPLY, NODE_NOTE, NODE_NOTE_TEXT, NODE_PROMPT, NODE_REPLY } from "./model"
import type { SessionStatus } from "../src/events/stream"

const exec = promisify(execFile)
const DEVICE_TOKEN = "caudra-device-token"
const STOP_TIMEOUT = 5_000
const TUI_TIMEOUT = 30_000
const PTY = String.raw`
import fcntl, os, pty, select, signal, struct, sys, termios
pid, master = pty.fork()
if pid == 0:
    os.execve(sys.argv[1], sys.argv[1:], os.environ)
def stop(*_):
    raise SystemExit()
signal.signal(signal.SIGTERM, stop)
signal.signal(signal.SIGINT, stop)
fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 140, 0, 0))
print("PTY_PID=" + str(pid), file=sys.stderr, flush=True)
try:
    while True:
        ready, _, _ = select.select([master, sys.stdin.fileno()], [], [])
        for source in ready:
            try:
                data = os.read(source, 8192)
            except OSError:
                raise SystemExit()
            if not data:
                raise SystemExit()
            os.write(sys.stdout.fileno() if source == master else master, data)
finally:
    try:
        os.kill(pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    os.waitpid(pid, 0)
`

declare global {
  interface Window { linkStatuses: Record<string, SessionStatus> }
}

async function stop(child: ChildProcess) {
  if (child.exitCode !== null || child.signalCode !== null) return
  const ended = once(child, "exit")
  child.kill("SIGTERM")
  const force = setTimeout(() => child.kill("SIGKILL"), STOP_TIMEOUT)
  try { await ended } finally { clearTimeout(force) }
}

test("a same-state TUI accepts linked control, hides private tabs, and offers Move to server after unlinking", async ({ page }, info) => {
  test.skip(process.platform !== "linux", "The native PTY fixture requires Linux")
  test.setTimeout(90_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, `linked-tui-${info.project.name}`)
  const config = join(process.env.E2E_ARTIFACTS!, `tui-config-${info.project.name}`)
  const namespace = runtime.env.CAUDRA_NAMESPACE
  await mkdir(root, { mode: 0o700 })
  await mkdir(join(config, namespace), { recursive: true, mode: 0o700 })
  await copyFile(join(runtime.env.XDG_CONFIG_HOME, namespace, "providers.toml"), join(config, namespace, "providers.toml"))
  await writeFile(join(config, namespace, "caudra.toml"), `version = 6
[experimental]
serve = true
[provider]
default_model = "scripted/scripted"
allowed_models = ["scripted/*"]
[models]
refresh = false
[telemetry]
enabled = false
[ui]
update_check = false
changelog_on_update = false
splash_animation = false
theme = "caudra-dark"
[link]
auto_local = true
allow_new_sessions = false
`, { mode: 0o600 })
  await page.addInitScript(() => {
    const observed = window
    observed.linkStatuses = {}
    window.fetch = new Proxy(window.fetch, { async apply(fetch, receiver, args) {
      const response: Response = await Reflect.apply(fetch, receiver, args)
      if (String(args[0]).endsWith("/api/events") && response.ok && response.body) {
        const reader = response.clone().body!.pipeThrough(new TextDecoderStream()).getReader()
        void (async () => {
          let pending = ""
          for (;;) {
            const { done, value } = await reader.read()
            if (done) return
            pending += value
            const blocks = pending.split("\n\n")
            pending = blocks.pop()!
            for (const block of blocks) {
              const event = block.split("\n").find((line) => line.startsWith("event: "))?.slice(7)
              const data = block.split("\n").find((line) => line.startsWith("data: "))?.slice(6)
              if (!data) continue
              if (event === "snapshot") {
                observed.linkStatuses = Object.fromEntries((JSON.parse(data) as SessionStatus[]).map((status) => [status.session, status]))
              } else if (event === "status") {
                const status = JSON.parse(data) as SessionStatus
                if (status.holder === null) delete observed.linkStatuses[status.session]
                else observed.linkStatuses[status.session] = status
              }
            }
          }
        })().catch(() => undefined)
      }
      return response
    } })
  })
  const sockets: { url: string; methods: string[] }[] = []
  page.on("websocket", (socket) => {
    const observed = { url: socket.url(), methods: [] as string[] }
    sockets.push(observed)
    socket.on("framesent", ({ payload }) => {
      const message = JSON.parse(payload.toString())
      if (typeof message.method === "string") observed.methods.push(message.method)
    })
  })
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  const tui = spawn("python3", ["-u", "-c", PTY, runtime.binary, "--permission-mode", "ask", "--prompt", IMAGE_PROMPT], {
    cwd: root, env: { ...runtime.env, XDG_CONFIG_HOME: config, TERM: "xterm-256color" }, stdio: "pipe",
  })
  let screen = ""
  let stderr = ""
  tui.stdout!.on("data", (bytes) => { screen = (screen + bytes.toString()).slice(-262_144) })
  tui.stderr!.on("data", (bytes) => { stderr += bytes.toString() })
  const command = (text: string) => tui.stdin!.write(`\x01\x7f\x1b[200~${text}\x1b[201~\r`)
  try {
    await expect.poll(() => stderr, { timeout: TUI_TIMEOUT }).toMatch(/PTY_PID=\d+/)
    const pid = Number(stderr.match(/PTY_PID=(\d+)/)![1])
    const owner = () => page.evaluate((pid) => Object.values(window.linkStatuses).find((status) => status.held_by?.pid === pid), pid)
    await expect.poll(owner, { timeout: TUI_TIMEOUT }).toMatchObject({ holder: "terminal", held_by: { pid, kind: "tui" } })
    const status = (await owner())!
    expect(status.node).not.toBe("self")
    expect(status.held_by!.node).toBe(status.node)
    const nodes = await page.evaluate(async (key) => (await fetch("/api/nodes", { headers: { Authorization: `Bearer ${localStorage.getItem(key)}` } })).json(), DEVICE_TOKEN)
    expect(nodes).toContainEqual(expect.objectContaining({ id: status.node, kind: "local", instances: expect.arrayContaining([
      expect.objectContaining({ instance: status.held_by!.instance, pid, process_kind: "tui", policy: expect.objectContaining({ allow_new_sessions: false }) }),
    ]) }))

    await page.goto(`/sessions/${status.session}`)
    await expect(page.getByTestId("prompt")).toBeVisible()
    await expect(page.getByText(IMAGE_REPLY, { exact: true })).toBeVisible()
    await expect(page.getByTestId("held-banner")).toHaveCount(0)
    command("/link status")
    await expect.poll(() => screen).toContain("ADE · 1 client")
    tui.stdin!.write("\x1b")
    await page.getByTestId("prompt").fill(NODE_PROMPT)
    await page.getByTestId("send").click()
    const approval = page.getByTestId("permission-card")
    await expect(approval).toBeVisible()
    await approval.locator('[data-kind="allow_once"]').click()
    await expect(page.getByText(NODE_REPLY, { exact: true })).toBeVisible()
    await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
    expect(await readFile(join(root, NODE_NOTE), "utf8")).toBe(NODE_NOTE_TEXT)
    await expect.poll(() => screen).toContain(NODE_PROMPT)
    expect(sockets.flatMap((socket) => socket.methods)).not.toContain("_caudra/session/read")
    const route = sockets.find((socket) => socket.methods.includes("session/prompt"))!
    expect(new URL(route.url).searchParams.get("node")).toBe(status.node)
    expect(new URL(route.url).searchParams.get("instance")).toBe(status.held_by!.instance)
    await expect(page.getByTestId("held-banner")).toHaveCount(0)

    const row = page.locator(`[data-testid="session-row"][data-session-id="${status.session}"]`)
    const phone = info.project.name === "phone"
    if (phone) await page.getByRole("button", { name: "Toggle Sidebar", exact: true }).click()
    await expect(row).toBeVisible()
    command("/link private")
    await expect.poll(() => page.evaluate((id) => window.linkStatuses[id], status.session)).toBeUndefined()
    await expect(row).toHaveCount(0)
    const hidden = await page.evaluate(async ({ id, key }) => {
      const headers = { Authorization: `Bearer ${localStorage.getItem(key)}` }
      const detail = await fetch(`/api/n/self/sessions/${id}`, { headers })
      const held = await fetch("/api/n/self/sessions/held", { headers }).then((response) => response.json())
      const projects = await fetch("/api/n/self/projects", { headers }).then((response) => response.json())
      return { detail: detail.status, held, projects }
    }, { id: status.session, key: DEVICE_TOKEN })
    expect(hidden.detail).toBe(404)
    expect(hidden.held).not.toContainEqual(expect.objectContaining({ id: status.session }))
    expect(JSON.stringify(hidden.projects)).not.toContain(status.session)
    if (phone) await page.keyboard.press("Escape")
    await page.goto(`/sessions/${status.session}`)
    await expect(page.getByTestId("held-banner")).toHaveCount(0)
    await expect(page.getByText(IMAGE_REPLY, { exact: true })).toHaveCount(0)
    command("/link public")
    await expect.poll(owner).toMatchObject({ session: status.session, held_by: { pid } })
    await page.goto(`/sessions/${status.session}`)
    await expect(page.getByText(NODE_REPLY, { exact: true })).toBeVisible()

    const beforeOff = await lastLogged(page)
    command("/link off")
    await expect.poll(() => page.evaluate((id) => window.linkStatuses[id], status.session)).toMatchObject({ node: "self", holder: "terminal" })
    const fallback = await page.evaluate((id) => window.linkStatuses[id], status.session)
    expect(fallback!.held_by).toBeUndefined()
    const linkedKey = instanceKey(status.held_by!.node, status.held_by!.instance)
    await expect(page.getByTestId("node-chip")).toHaveAttribute("data-reach", "offline")
    await expect
      .poll(async () => (await loggedSince(page, beforeOff)).map((entry) => entry.msg))
      .toContainEqual(expect.objectContaining({ type: "SocketClosed", key: linkedKey }))
    const afterOff = (await loggedSince(page, beforeOff)).flatMap((entry) => entry.effects)
    expect(afterOff).not.toContainEqual(expect.objectContaining({ type: "OpenSocket", key: linkedKey }))
    expect(afterOff).not.toContainEqual(expect.objectContaining({ type: "StartTimer", then: { type: "RetryElapsed", key: linkedKey } }))

    await page.goto(`/sessions/${status.session}`)
    const held = page.getByTestId("held-banner")
    await expect(held).toContainText(`TUI (pid ${pid})`)
    await expect(page.getByTestId("prompt")).toBeDisabled()
    await expect(page.getByText(IMAGE_REPLY, { exact: true })).toHaveCount(0)
    await expect(page.getByTestId("take-over-now")).toBeVisible()
    await page.getByTestId("take-over").click()
    await expect(held).toHaveCount(0)
    await expect(page.getByTestId("prompt")).toBeEnabled()
    await expect(page.getByText(NODE_REPLY, { exact: true })).toBeVisible()
    await expect.poll(() => page.evaluate((id) => window.linkStatuses[id], status.session)).toMatchObject({ node: "self", holder: "server" })
    expect(sockets.flatMap((socket) => socket.methods)).not.toContain("_caudra/session/read")
    expect(sockets.flatMap((socket) => socket.methods)).not.toContain("_caudra/session/unfollow")
  } finally {
    await stop(tui)
    await info.attach("native-tui", { body: screen + "\n" + stderr, contentType: "text/plain" })
  }
})
