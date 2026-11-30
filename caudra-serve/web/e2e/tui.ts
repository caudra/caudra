import { spawn, type ChildProcess } from "node:child_process"
import { once } from "node:events"
import { copyFile, mkdir, writeFile } from "node:fs/promises"
import { join } from "node:path"
import type { Page } from "@playwright/test"

import type { SessionStatus } from "../client/src/events/stream"

const STOP_TIMEOUT = 5_000
const KEPT_SCREEN_BYTES = 262_144
const STYLE = /\x1b\[[0-9;?]*[A-Za-z]/g
const PTY = String.raw`
import fcntl, os, pty, select, signal, struct, sys, termios
pid, master = pty.fork()
if pid == 0:
    os.execve(sys.argv[1], sys.argv[1:], os.environ)
def stop(*_):
    raise SystemExit()
signal.signal(signal.SIGTERM, stop)
signal.signal(signal.SIGINT, stop)
widths = [140, 139]
def resize(*_):
    widths.reverse()
    fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", 40, widths[0], 0, 0))
signal.signal(signal.SIGUSR1, resize)
resize()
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

/** Keeps every session's status the page's event stream says, by session,
 * in `window.linkStatuses`. */
export async function watchLinkStatuses(page: Page) {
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
}

/** The status of the session the process `pid` holds, once the page heard it. */
export function heldBy(page: Page, pid: number): Promise<SessionStatus | undefined> {
  return page.evaluate((pid) => Object.values(window.linkStatuses).find((status) => status.held_by?.pid === pid), pid)
}

export interface Runtime {
  binary: string
  project: string
  env: Record<string, string>
}

/** A TUI in a pseudo-terminal that links its sessions to the serve the
 * runtime runs, and what it drew. */
export interface Tui {
  process: ChildProcess
  /** What it drew lately, with its styling stripped. */
  screen: () => string
  /** Resizes the terminal so the TUI draws all of its screen again rather
   * than only the cells that changed. */
  redraw: () => void
  stderr: () => string
  /** Replaces what the focused input holds with `text` and sends it. */
  command: (text: string) => void
  stop: () => Promise<void>
}

/** Starts the TUI in `root` with its own config beside the runtime's
 * providers, linked to the local serve, run with `args`; `settings` ends
 * that config, its leading keys in its `[ui]` table. */
export async function startTui(runtime: Runtime, root: string, config: string, args: string[], settings = ""): Promise<Tui> {
  const namespace = runtime.env.CAUDRA_NAMESPACE
  await mkdir(root, { recursive: true, mode: 0o700 })
  await mkdir(join(config, namespace), { recursive: true, mode: 0o700 })
  await copyFile(join(runtime.env.XDG_CONFIG_HOME, namespace, "providers.toml"), join(config, namespace, "providers.toml"))
  await writeFile(join(config, namespace, "caudra.toml"), `version = 7
[experimental]
serve = true
[provider]
default_model = "scripted/scripted"
allowed_models = ["scripted/*"]
[models]
refresh = false
[telemetry]
enabled = false
[link]
auto_local = true
allow_new_sessions = false
[ui]
update_check = false
changelog_on_update = false
splash_animation = false
theme = "caudra-dark"
${settings}`, { mode: 0o600 })
  const child = spawn("python3", ["-u", "-c", PTY, runtime.binary, ...args], {
    cwd: root, env: { ...runtime.env, XDG_CONFIG_HOME: config, TERM: "xterm-256color" }, stdio: "pipe",
  })
  let screen = ""
  let stderr = ""
  child.stdout!.on("data", (bytes) => { screen = (screen + bytes.toString()).slice(-KEPT_SCREEN_BYTES) })
  child.stderr!.on("data", (bytes) => { stderr += bytes.toString() })
  return {
    process: child,
    screen: () => screen.replace(STYLE, ""),
    redraw: () => child.kill("SIGUSR1"),
    stderr: () => stderr,
    command: (text) => child.stdin!.write(`\x01\x7f\x1b[200~${text}\x1b[201~\r`),
    stop: async () => {
      if (child.exitCode !== null || child.signalCode !== null) return
      const ended = once(child, "exit")
      child.kill("SIGTERM")
      const force = setTimeout(() => child.kill("SIGKILL"), STOP_TIMEOUT)
      try { await ended } finally { clearTimeout(force) }
    },
  }
}
