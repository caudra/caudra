import { spawn, type ChildProcess } from "node:child_process"
import { createWriteStream, type WriteStream } from "node:fs"
import { appendFile, chmod, copyFile, mkdir, mkdtemp, readdir, readFile, realpath, rm, writeFile } from "node:fs/promises"
import { homedir, tmpdir } from "node:os"
import { dirname, join, resolve } from "node:path"

import { APPS_DRAFT, APPS_REPUBLISH_PROMPT, BATCH_CHILD_A_LABEL, BATCH_CHILD_B_DONE, BATCH_CHILD_B_LABEL, BATCH_CHILDREN_PROMPT, BATCH_CHILDREN_REPLY, BTW_ANSWER, BTW_QUESTION, CHILD_A_LABEL, CHILD_A_STARTED, CHILD_A_WAIT, CHILD_B_DONE, CHILD_B_LABEL, CHILD_B_STARTED, CHILD_B_WAIT, CHILD_GUIDE, CHILD_GUIDED_REPLY, CHILDREN_PROMPT, CHILDREN_REPLY, DECISION_PROMPT, DECISION_REPLY, DIFF_AFTER, DIFF_BEFORE, DIFF_PROMPT, DIFF_REPLY, HANDOFF_DONE, HANDOFF_PROMPT, HANDOFF_STATUS, HOLD_DONE, HOLD_PROMPT, HOLD_STATUS, IMAGE_PROMPT, IMAGE_REPLY, LIVE_AGAIN_PROMPT, LIVE_DONE, LIVE_FIRST, LIVE_PROMPT, NODE_PROMPT, NODE_REPLY, PLAN_READY_DONE, PLAN_READY_PROMPT, PHONE_MARKDOWN_PROMPT, PLAN_READY_REPLY, QUEUE_HOLD_DONE, QUEUE_HOLD_PROMPT, QUEUE_HOLD_STATUS, QUEUE_PROMPT, QUEUE_REPLY, RESUME_DONE, RESUME_PROMPT, RESUME_STATUS, scriptedModel, SHELL_CHILD_DONE, SHELL_CHILD_LABEL, SHELL_CHILD_OUTPUT, SHELL_CHILD_PROMPT, SHELL_CHILD_REPLY, SHELL_MOVE_PROMPT, SHELL_MOVE_REPLY, SHELL_MOVE_STARTED, SHELL_VIEW_FIRST, SHELL_VIEW_PROMPT, SHELL_VIEW_REPLY, SHELL_VIEW_SECOND, SMOKE_PROMPT, SMOKE_REPLY, TWO_LINE_FIRST, TWO_LINE_PROMPT, TWO_LINE_REPLY, TWO_LINE_SECOND, UPGRADE_PROMPT, UPGRADE_REPLY, W8B_REPLY } from "../../caudra-serve/web/e2e/model"
import { liveCard, textBounds, type LiveCard } from "./live-card"
import { systemBars } from "./system-bars"
import { CLIENT_CAPABILITIES } from "../../caudra-serve/web/client/src/acp/wire"
import type { Board } from "../../caudra-serve/web/client/src/board/api"
import type { Project } from "../../caudra-serve/web/client/src/projects/api"
import { NOTES } from "../../caudra-serve/web/client/src/receipt/review"
import { GUIDANCE_SENT } from "../../caudra-serve/web/client/src/orchestration/model"
import { CONNECTION_NOTES } from "../../caudra-serve/web/client/src/connection/diagnosis"

const ROOT = await mkdtemp(join(tmpdir(), "mobile-e2e-"))
const MOBILE = resolve(import.meta.dirname, "..")
const NAMESPACE = `mobile-e2e-${process.pid}`
const SERIAL = process.env.ANDROID_SERIAL ?? "emulator-5554"
const APP = process.env.MOBILE_APP_ID ?? "ai.caudra.app.debug"
const SCHEME = process.env.MOBILE_SCHEME ?? "caudra-debug"
/** The APK to install with `adb install -r` before the run, as for a release build that runs without Metro. */
const APK = process.env.MOBILE_E2E_APK
/** An older build of the same app to pair first, then upgrade in place to `APK`. */
const PREVIOUS_APK = process.env.MOBILE_E2E_PREVIOUS_APK
const CAMERA = "android.permission.CAMERA"
const SDK = process.env.ANDROID_HOME ?? join(homedir(), "Android/sdk")
const ADB = join(SDK, "platform-tools/adb")
const MAESTRO = process.env.MAESTRO_BIN ?? join(homedir(), ".maestro/bin/maestro")
const BINARY = join(ROOT, "caudra")
const PROJECT = join(ROOT, "project")
const RECEIPT_FILE = "receipt.txt"
/** The app's log for the whole run, beside the server's in the artifacts. */
const LOGCAT_FILE = "logcat.txt"
const FIXTURE_HEAD = "c0ffee0000000000000000000000000000000007"
const SHARE_TEXT = "https://example.test/shared-from-another-app"
const LINK_PROMPT = "Summarize the fixture file"
/** The name server-name.yaml gives the paired server on the phone. */
const SERVER_LABEL = "Test bench"
/** The name server-name.yaml gives the server for every device. */
const HUB_LABEL = "Shared bench"
/** What queue-edit.yaml queues first. It names no scripted prompt, so only the edit that adds one gets its reply. */
const QUEUE_DRAFT = "Wait in the queue until the phone edits this."
/** The worktree image the markdown reply shows, and the picture the runner puts there. */
const CHART_FILE = "assets/session chart.png"
const CHART_SOURCE = join(MOBILE, "assets/icon.png")
/** The scripted model's decision endpoint in providers.toml, which decisions.yaml's new session screens with. */
const DECISIONS_ENDPOINT = "fixture"
const DECISIONS_OFF = "off"
const TALLY_APP = "tally_phone"
const LEDGER_APP = "ledger_phone"
const FIXTURE_APPS = [
  { name: TALLY_APP, description: "Counts the presses of one button.", ui: true },
  { name: LEDGER_APP, description: "Adds up the expenses of one trip.", ui: false },
]
const APPS_SEARCH = "ledger"
const APPS_MISS = "zzz"
const READ_TOOL = "count"
const APP_UI_SOURCE = `import { Button, Stack, Text, useTool } from "@caudra/app-ui";

export default function Tally() {
  const { data } = useTool<number>("count");
  return <Stack gap={2} className="p-4">
    <Text>Count: {data ?? "…"}</Text>
    <Button onClick={() => window.caudra.call("bump").catch(() => {})}>Add one</Button>
  </Stack>;
}
`
const PERMISSION_REQUEST = "session/request_permission"
const ALLOW_ONCE = "allow_once"
/** "1" when the image must promote the live card to a status bar chip, "0" when it must not; unset only reports it. */
const PROMOTED = process.env.MOBILE_LIVE_PROMOTED
const LIVE_WAIT_MS = 60_000
const POLL_MS = 500
const AM_KILL_WAIT_MS = 5_000
const RESUME_WAIT_MS = 10_000
const BARS_WAIT_MS = 10_000
const LAUNCHER = "android.intent.category.LAUNCHER"
/** Whether Gboard shows beside the emulator's hardware keyboard, which the terminal keyboard checks need. */
const SHOW_IME_SETTING = ["secure", "show_ime_with_hard_keyboard"]
const UNSET = "null"
const IME_SHOWN = "mInputShown=true"
/** How long the on-screen keyboard must stay down for a check that nothing raised it. */
const IME_SETTLE_MS = 3_000
const IME_WAIT_MS = 10_000
/** What the runner types on the hardware keyboard, with `input text`'s %s for a space; terminal-keyboard-finish.yaml waits for its output. */
const HARDWARE_LINE = "echo%shardkeys"
/** How long pairing may take to hand the server the app's push subscription. */
const PUSH_WAIT_MS = 60_000
const PROGRESS_STYLE = "ProgressStyle"
/** The live turn's todo count, and the length LiveCard.kt gives each todo's segment. */
const LIVE_STEPS = 3
const STEP_LENGTH = 2
const METRO = 8081
const METRO_PORT = `tcp:${METRO}`
const METRO_MANIFEST = `http://127.0.0.1:${METRO}/`
const MANIFEST_HEADERS = { "expo-platform": "android", accept: "application/expo+json,application/json" }
const DISMISSED = "refused a live push: DISMISSED"
/** The card's text while the turn waits after its first todo, which live-swipe.yaml opens the shade on. */
const SWIPED_TEXT = "Step 2 of 3: Fix the bug"
/** Where the swipe ends, as a share of the screen's width, and how long it takes: a slow, full swipe the shade reads as a dismissal. */
const SWIPE_END = 0.95
const SWIPE_MS = 300
const ONGOING_CHECK = "the card is ongoing"
const PROMOTION_CHECK = PROMOTED === "1" ? "the card is promoted" : PROMOTED === "0" ? "the card is not promoted" : "promotion (MOBILE_LIVE_PROMOTED is unset)"
const CHIP_CHECK = "the chip shows the todo count"
const UNPIN_CHECK = "Unpin holds across process death"
const SWIPE_CHECK = "a swipe holds across process death"
const REVIEW_CHECK = "Review opens the chat"
const END_CHECK = "the card ends with its turn"
const LIVE_CHECKS = [ONGOING_CHECK, PROMOTION_CHECK, CHIP_CHECK, UNPIN_CHECK, SWIPE_CHECK, REVIEW_CHECK, END_CHECK]
/** The live card checks that passed, in order, for the summary: which ones run depends on the device's image. */
const ran: string[] = []
const env = {
  ...process.env,
  CAUDRA_NAMESPACE: NAMESPACE,
  CAUDRA_INTEGRATIONS_FIXTURES: join(ROOT, "integrations"),
  XDG_CONFIG_HOME: join(ROOT, "config"),
  XDG_STATE_HOME: join(ROOT, "state"),
  XDG_DATA_HOME: join(ROOT, "data"),
  XDG_CACHE_HOME: join(ROOT, "cache"),
  CAUDRA_MODELS_REFRESH: "0",
  CAUDRA_ENABLE_TELEMETRY: "0",
  MAESTRO_CLI_NO_ANALYTICS: "1",
  MAESTRO_CLI_ANALYSIS_NOTIFICATION_DISABLED: "true",
}
const children = new Set<ChildProcess>()
const reversed: string[] = []
let logcat: { process: ChildProcess; file: WriteStream } | undefined
const model = scriptedModel((entry) => { void appendFile(join(ROOT, "model.jsonl"), JSON.stringify(entry) + "\n") })

function child(command: string, args: string[], options: { inherit?: boolean; cwd?: string } = {}) {
  const running = spawn(command, args, { env, cwd: options.cwd ?? PROJECT, stdio: options.inherit ? "inherit" : ["ignore", "pipe", "pipe"] })
  children.add(running)
  running.once("error", () => children.delete(running))
  running.once("close", () => children.delete(running))
  return running
}

async function run(command: string, args: string[], inherit = false): Promise<string> {
  const running = child(command, args, { inherit })
  let output = ""
  running.stdout?.on("data", (data) => { output += data })
  running.stderr?.on("data", (data) => { void appendFile(join(ROOT, "commands.log"), data) })
  return new Promise((resolve, reject) => {
    running.once("error", reject)
    running.once("exit", (code) => code === 0 ? resolve(output) : reject(new Error(`${command} exited ${code}; artifacts: ${ROOT}`)))
  })
}

function ready(server: ChildProcess): Promise<string> {
  return new Promise((resolve, reject) => {
    let output = ""
    const timeout = setTimeout(() => reject(new Error(`Server startup timed out; see ${ROOT}/server.log`)), 60_000)
    server.once("error", (error) => { clearTimeout(timeout); reject(error) })
    server.once("exit", (code) => { clearTimeout(timeout); reject(new Error(`Server exited ${code}`)) })
    server.stdout!.on("data", (chunk) => {
      output += chunk
      const link = output.match(/http:\/\/127\.0\.0\.1:\d+\/#code=[A-Za-z0-9_-]+/)
      if (link) { clearTimeout(timeout); resolve(new URL(link[0]).origin) }
    })
  })
}

async function pairingLink(): Promise<string> {
  const output = await run(BINARY, ["serve", "pair", "--interface", "127.0.0.1"])
  const link = output.match(/http:\/\/127\.0\.0\.1:\d+\/#code=[A-Za-z0-9_-]+/)
  if (!link) throw new Error("serve pair did not print a loopback sign-in link")
  return link[0]
}

async function prepareReceipt() {
  await run("git", ["init", "-q", "-b", "feature"])
  await run("git", ["remote", "add", "origin", "https://github.com/octo/hello.git"])
  await writeFile(join(PROJECT, RECEIPT_FILE), "Before review\n")
  await run("git", ["add", "fixture.txt", RECEIPT_FILE])
  await run("git", ["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false", "commit", "-qm", "Receipt fixture"])
  const head = (await run("git", ["rev-parse", "HEAD"])).trim()
  await writeFile(join(PROJECT, RECEIPT_FILE), "After review\n")
  const source = resolve(MOBILE, "../caudra-serve/web/e2e/fixtures/integrations")
  const target = env.CAUDRA_INTEGRATIONS_FIXTURES
  await mkdir(target)
  for (const file of await readdir(source)) {
    if (!file.includes("api.github.com") || !file.endsWith(".json")) continue
    const body = await readFile(join(source, file), "utf8")
    await writeFile(join(target, file.replaceAll(FIXTURE_HEAD, head)), body.replaceAll(FIXTURE_HEAD, head))
  }
  return head
}

function appSource(name: string, description: string): string {
  return `export const meta = {
  name: ${JSON.stringify(name)},
  description: ${JSON.stringify(description)},
  tools: {
    ${READ_TOOL}: { description: "Reads the count.", input: { type: "object", additionalProperties: false }, read_only: true },
    bump: { description: "Adds one to the count.", input: { type: "object", additionalProperties: false }, destructive: true },
  },
};

export async function ${READ_TOOL}(_input: {}, ctx: AppContext) {
  return (await ctx.state.get<number>("count")) ?? 0;
}

export async function bump(_input: {}, ctx: AppContext) {
  const next = ((await ctx.state.get<number>("count")) ?? 0) + 1;
  await ctx.state.put("count", next);
  return next;
}
`
}

async function writeAppDraft(app: (typeof FIXTURE_APPS)[number]) {
  const draft = join(PROJECT, APPS_DRAFT)
  await rm(draft, { recursive: true, force: true })
  await mkdir(app.ui ? join(draft, "ui") : draft, { recursive: true })
  await writeFile(join(draft, "app.ts"), appSource(app.name, app.description))
  if (app.ui) await writeFile(join(draft, "ui", "index.tsx"), APP_UI_SOURCE)
}

async function appsFixture(origin: string, headers: Record<string, string>): Promise<string> {
  const listed = await fetch(`${origin}/api/apps`, { headers })
  if (!listed.ok) throw new Error(`The apps list failed (${listed.status}); artifacts: ${ROOT}`)
  const { apps } = await listed.json() as { apps: { name: string; revision: string }[] }
  const missing = FIXTURE_APPS.filter((app) => !apps.some((listedApp) => listedApp.name === app.name))
  if (missing.length > 0) throw new Error(`The fixture apps ${missing.map((app) => app.name).join(", ")} were not published; see ${ROOT}/model.jsonl`)
  const tally = apps.find((app) => app.name === TALLY_APP)!
  const call = await fetch(`${origin}/api/apps/${TALLY_APP}/call`, { method: "POST", headers, body: JSON.stringify({ revision: tally.revision, tool: READ_TOOL, input: {} }) })
  const called = await call.text()
  if (!call.ok || !(JSON.parse(called) as { ok: boolean }).ok) throw new Error(`The fixture app call failed (${call.status}): ${called}`)
  const runs = await fetch(`${origin}/api/apps/${TALLY_APP}/runs`, { headers })
  if (!runs.ok) throw new Error(`The fixture app runs failed (${runs.status}): ${await runs.text()}`)
  const [run] = (await runs.json() as { runs: { run: string }[] }).runs
  if (!run) throw new Error(`The fixture app call left no run; artifacts: ${ROOT}`)
  return run.run
}

/** The runner's session for the app to open, the token the runner signed in with, and the fixture app's run. */
async function seed(origin: string) {
  const link = new URL(await pairingLink())
  const login = await fetch(`${origin}/auth/login`, {
    method: "POST", headers: { Origin: origin, "Content-Type": "application/json" },
    body: JSON.stringify({ code: new URLSearchParams(link.hash.slice(1)).get("code") }),
  })
  if (!login.ok) throw new Error(`Runner sign-in failed (${login.status})`)
  const { token } = await login.json() as { token: string }
  const headers = { Origin: origin, Authorization: `Bearer ${token}`, "Content-Type": "application/json" }
  const project = await fetch(`${origin}/api/n/self/projects`, { method: "POST", headers, body: JSON.stringify({ path: PROJECT }) })
  if (!project.ok) throw new Error(`Fixture project failed (${project.status}): ${await project.text()}`)
  const tree = (await project.json() as Project).worktrees?.find(tree => tree.main)
  if (!tree) throw new Error("The fixture project has no main checkout.")
  const board = `${origin}/api/n/self/worktrees/${encodeURIComponent(tree.id)}/board`
  const created = await fetch(`${board}/card/create`, { method: "POST", headers, body: JSON.stringify({ title: "Check the fixture" }) })
  if (!created.ok) throw new Error(`Creating the queue card failed (${created.status})`)
  const card = (await created.json() as Board).cards[0]!.id
  const linkedCheckout = async () => {
    const response = await fetch(board, { headers })
    const links = (await response.json() as Board).cards.find(item => item.id === card)?.sessions
    return links?.length === 1 && links[0]!.how === "launched" && links[0]!.cwd !== PROJECT && links[0]!.cwd
  }
  const forge = await fetch(`${origin}/api/integrations/connections`, {
    method: "POST", headers,
    body: JSON.stringify({ integration: "github", host: "github.com", source: "token", fields: { token: "fixture-token" } }),
  })
  if (!forge.ok) throw new Error(`Fixture connection failed (${forge.status}): ${await forge.text()}`)
  const ticket = await fetch(`${origin}/api/acp/ticket`, { method: "POST", headers: { Origin: origin, Authorization: `Bearer ${token}` } })
  if (!ticket.ok) throw new Error(`Runner ticket failed (${ticket.status})`)
  const { ticket: value } = await ticket.json() as { ticket: string }
  const socket = new WebSocket(`${origin.replace("http:", "ws:")}/api/acp?node=self`, {
    headers: { Origin: origin, "Sec-WebSocket-Protocol": `caudra.acp, caudra.ticket.${value}` },
  })
  await new Promise<void>((resolve, reject) => {
    socket.onopen = () => resolve()
    socket.onerror = () => reject(new Error("Runner ACP connection failed"))
  })
  let next = 0
  const request = <T>(method: string, params: unknown): Promise<T> => new Promise((resolve, reject) => {
    const id = ++next
    const timeout = setTimeout(() => { socket.removeEventListener("message", receive); reject(new Error(`${method} timed out`)) }, 30_000)
    function receive(event: MessageEvent) {
      const message = JSON.parse(String(event.data))
      if (message.id !== id || message.method) return
      clearTimeout(timeout)
      socket.removeEventListener("message", receive)
      if (message.error) reject(new Error(JSON.stringify(message.error)))
      else resolve(message.result)
    }
    socket.addEventListener("message", receive)
    socket.send(JSON.stringify({ jsonrpc: "2.0", id, method, params }))
  })
  let publisher: string | undefined
  socket.addEventListener("message", (event: MessageEvent) => {
    const message = JSON.parse(String(event.data))
    if (message.method !== PERMISSION_REQUEST || message.params?.sessionId !== publisher) return
    const allow = (message.params.options as { optionId: string; kind: string }[]).find((option) => option.kind === ALLOW_ONCE)
    const outcome = allow ? { outcome: "selected", optionId: allow.optionId } : { outcome: "cancelled" }
    socket.send(JSON.stringify({ jsonrpc: "2.0", id: message.id, result: { outcome } }))
  })
  try {
    // A session keeps the child-work tier of the client that opened it, so the runner opens it as the app would.
    await request("initialize", { protocolVersion: 1, clientCapabilities: CLIENT_CAPABILITIES })
    publisher = (await request<{ sessionId: string }>("session/new", { cwd: PROJECT, mcpServers: [] })).sessionId
    for (const app of FIXTURE_APPS) {
      await writeAppDraft(app)
      await request("session/prompt", { sessionId: publisher, prompt: [{ type: "text", text: APPS_REPUBLISH_PROMPT }] })
    }
    await rm(join(PROJECT, APPS_DRAFT), { recursive: true, force: true })
    const appRun = await appsFixture(origin, headers)
    const { sessionId } = await request<{ sessionId: string }>("session/new", { cwd: PROJECT, mcpServers: [] })
    await request("session/set_config_option", { sessionId, configId: "permissions", value: "ask" })
    await request("session/prompt", { sessionId, prompt: [{ type: "text", text: "Prepare the mobile test session." }] })
    return { session: sessionId, token, appRun, card, linkedCheckout }
  } finally {
    socket.close()
  }
}

/** Ends the app's log stream and waits until its file holds every line it read. */
async function stopLogcat() {
  if (!logcat || logcat.file.closed) return
  const closed = new Promise((resolve) => logcat!.file.once("close", resolve))
  logcat.process.kill("SIGTERM")
  await closed
}

async function cleanup() {
  await stopLogcat()
  await Promise.all([...children].map(async (running) => {
    if (running.exitCode !== null || running.signalCode !== null) return
    const exited = new Promise<void>((resolve) => running.once("exit", () => resolve()))
    running.kill("SIGTERM")
    const timeout = setTimeout(() => running.kill("SIGKILL"), 5000)
    await exited
    clearTimeout(timeout)
  }))
  model.stop(true)
  for (const port of reversed) await run(ADB, ["-s", SERIAL, "reverse", "--remove", port]).catch(console.error)
  await Promise.all(["config", "state", "data", "cache", "project", "caudra"].map((path) => rm(join(ROOT, path), { recursive: true, force: true })))
}
/** Polls `probe` until it finds something, failing after `ms`. */
async function until<T>(what: string, probe: () => Promise<T | null | false>, ms = LIVE_WAIT_MS): Promise<T> {
  const deadline = Date.now() + ms
  for (;;) {
    const found = await probe()
    if (found) return found
    if (Date.now() > deadline) throw new Error(`Timed out waiting for ${what}; artifacts: ${ROOT}`)
    await Bun.sleep(POLL_MS)
  }
}

/** Whether a device signed in to the server at `origin` handed it a push subscription, as the runner's `token` sees. */
async function pushSubscribed(origin: string, token: string): Promise<boolean> {
  const answer = await fetch(`${origin}/api/devices`, { headers: { Origin: origin, Authorization: `Bearer ${token}` } })
  if (!answer.ok) throw new Error(`The device list failed (${answer.status}); artifacts: ${ROOT}`)
  const devices = await answer.json() as { push: string | null }[]
  return devices.some((device) => device.push !== null)
}

async function card(): Promise<LiveCard | null> {
  return liveCard(await run(ADB, ["-s", SERIAL, "shell", "dumpsys", "notification", "--noredact"]), APP)
}

/**
 * Where the card's bar stands once `done` of the live turn's todos are done. Android 16's segmented bar gives each step
 * `STEP_LENGTH` and holds the tracker halfway along the step in hand, as LiveCard.kt's progressSpec does. Older Android
 * shows a plain bar of done todos.
 */
function barAt(card: LiveCard, done: number): number {
  if (card.style !== PROGRESS_STYLE) return done
  return done < LIVE_STEPS ? done * STEP_LENGTH + STEP_LENGTH / 2 : LIVE_STEPS * STEP_LENGTH
}

async function cardAt(progress: number): Promise<LiveCard> {
  const shown = await until(`the live card at ${progress}`, async () => { const found = await card(); return found !== null && found.progress === barAt(found, progress) && found })
  if (!shown.ongoing) throw new Error(`The live card is not ongoing: ${JSON.stringify(shown)}`)
  passed(ONGOING_CHECK)
  if (PROMOTED !== undefined) {
    if (shown.promoted !== (PROMOTED === "1")) throw new Error(`The live card's promotion is not ${PROMOTED}: ${JSON.stringify(shown)}`)
    passed(PROMOTION_CHECK)
  }
  // Only Android 16 and later carry the chip, and a promoted card always does.
  if (shown.chip !== null || PROMOTED === "1") {
    if (!shown.chip?.startsWith(`${progress}/`)) throw new Error(`The live card's chip does not read ${progress}/n: ${JSON.stringify(shown)}`)
    passed(CHIP_CHECK)
  }
  console.log(`Live card: ${JSON.stringify(shown)}`)
  return shown
}

function passed(check: string) {
  if (!ran.includes(check)) ran.push(check)
}

function liveSummary(): string {
  const skipped = LIVE_CHECKS.filter((check) => !ran.includes(check))
  return `Live card checks passed: ${ran.join("; ") || "none"}. Not run: ${skipped.join("; ") || "none"}.`
}

/** Lets the scripted model's held turn go on, once it holds one. */
async function release() {
  await until("a held model turn", async () => {
    const answer = await fetch(`http://127.0.0.1:${model.port}/release`, { method: "POST" })
    return ((await answer.json()) as { count: number }).count > 0
  })
}

/** Kills the backgrounded app the way Android reclaims memory, never with force-stop, which would stop its push receiver too. */
async function killApp() {
  const pid = () => run(ADB, ["-s", SERIAL, "shell", "pidof", APP]).then((output) => output.trim(), () => null)
  await run(ADB, ["-s", SERIAL, "shell", "am", "kill", APP])
  if (await until("am kill to end the app", async () => (await pid()) === null, AM_KILL_WAIT_MS).catch(() => false)) return
  // `am kill` spares a process Android does not count as cached, as after a card's dismissal starts it. The low-memory
  // killer does not wait for that, and neither does a kill from the app's own user.
  // `run-as` needs a debuggable build. A release build on a userdebug image is killed as root instead.
  const running = await pid()
  if (running) await run(ADB, ["-s", SERIAL, "shell", "run-as", APP, "kill", "-9", running]).catch(() => run(ADB, ["-s", SERIAL, "shell", "su", "0", "kill", "-9", running]))
  await until("the app's process to end", async () => (await pid()) === null)
}

/**
 * A debug build runs the bundle it loaded from Metro at launch, even when that Metro since served another checkout or
 * older sources. Checks that Metro serves this checkout, then restarts the app so it loads the current bundle.
 */
async function freshBundle() {
  type Manifest = { extra?: { expoClient?: { _internal?: { projectRoot?: string } } } }
  const manifest = await fetch(METRO_MANIFEST, { headers: MANIFEST_HEADERS }).then((answer) => answer.json() as Promise<Manifest>).catch(() => null)
  const served = manifest?.extra?.expoClient?._internal?.projectRoot
  const here = await realpath(MOBILE)
  if (!served || (await realpath(served).catch(() => served)) !== here) {
    throw new Error(`Metro on port ${METRO} serves ${served ?? "no Expo project"}, not ${here}. Start it with \`bun run start\` in ${here}.`)
  }
  await killApp()
  await launch("/")
}

/** Opens `path` in an app whose process just ended. A start sent while the activity manager still removes the killed app's task can be lost, so it repeats until the app shows. */
async function launch(path: string) {
  await until("the restarted app to show", async () => {
    await openApp(path)
    return until("the app's activity to resume", resumed, RESUME_WAIT_MS).catch(() => false)
  })
}

async function resumed(): Promise<boolean> {
  // The killed app's record can stay on top a moment after its process died, so a lost start would pass for a resumed one.
  const running = await run(ADB, ["-s", SERIAL, "shell", "pidof", APP]).then((output) => output.trim() !== "", () => false)
  if (!running) return false
  const activities = await run(ADB, ["-s", SERIAL, "shell", "dumpsys", "activity", "activities"])
  return /topResumedActivity=.*/.exec(activities)?.[0].includes(`${APP}/`) ?? false
}

/** Swipes the card away across the open shade, as a person would, and closes the shade once it is gone. */
async function swipeCard() {
  const shown = textBounds(await run(ADB, ["-s", SERIAL, "exec-out", "uiautomator", "dump", "/dev/tty"]), SWIPED_TEXT)
  if (!shown) throw new Error(`The shade does not show "${SWIPED_TEXT}"; artifacts: ${ROOT}`)
  const width = Number(/(\d+)x\d+/.exec(await run(ADB, ["-s", SERIAL, "shell", "wm", "size"]))?.[1])
  const y = String(Math.round((shown.top + shown.bottom) / 2))
  await run(ADB, ["-s", SERIAL, "shell", "input", "swipe", String(shown.left), y, String(Math.round(width * SWIPE_END)), y, String(SWIPE_MS)])
  await until("the swiped card to leave the shade", async () => !(await card()))
  await run(ADB, ["-s", SERIAL, "shell", "cmd", "statusbar", "collapse"])
}

async function bars() {
  return systemBars(await run(ADB, ["-s", SERIAL, "shell", "dumpsys", "window", "displays"]))
}

async function barsShown(shown: boolean, when: string) {
  await until(`the system bars ${shown ? "shown" : "hidden"} ${when}`, async () => {
    const now = await bars()
    return now?.status === shown && now.navigation === shown
  }, BARS_WAIT_MS)
}

/**
 * Checks that a chat in full screen hides the system bars again after the shade opens over it, and after the app goes
 * to the background and comes back. Maestro cannot read the bars, so `dumpsys window` does.
 */
async function fullScreenBars() {
  await barsShown(false, "in full screen")
  await run(ADB, ["-s", SERIAL, "shell", "cmd", "statusbar", "expand-notifications"])
  await until("the shade to show the status bar", async () => (await bars())?.status === true, BARS_WAIT_MS)
  await run(ADB, ["-s", SERIAL, "shell", "cmd", "statusbar", "collapse"])
  await barsShown(false, "once the shade closes")
  await run(ADB, ["-s", SERIAL, "shell", "input", "keyevent", "KEYCODE_HOME"])
  await barsShown(true, "on the home screen")
  await run(ADB, ["-s", SERIAL, "shell", "monkey", "-p", APP, "-c", LAUNCHER, "1"])
  await until("the app's activity to resume", resumed, RESUME_WAIT_MS)
  await barsShown(false, "once the app comes back")
}

async function keyboardShown(): Promise<boolean> {
  return (await run(ADB, ["-s", SERIAL, "shell", "dumpsys", "input_method"])).includes(IME_SHOWN)
}

/** Fails when the on-screen keyboard shows at any time in the next `IME_SETTLE_MS`. */
async function keyboardStaysDown(when: string) {
  const deadline = Date.now() + IME_SETTLE_MS
  while (Date.now() < deadline) {
    if (await keyboardShown()) throw new Error(`The on-screen keyboard showed ${when}; artifacts: ${ROOT}`)
    await Bun.sleep(POLL_MS)
  }
}

/**
 * Checks that a terminal raises the on-screen keyboard only from its keyboard button: never for a tap on its screen or
 * an extra key, nor when the app comes back, and that a tap still lets a hardware keyboard type. The compose field then
 * types into a shell, and its keyboard goes down as the field closes. A long press that selects text raises none either.
 * Maestro cannot see the keyboard, so `dumpsys input_method` does. Gboard stays down beside a hardware keyboard unless
 * the setting allows it, and then raises itself as the hardware keyboard types, so those checks come last.
 */
async function terminalKeyboard(maestro: (name: string) => Promise<string>) {
  const setting = (await run(ADB, ["-s", SERIAL, "shell", "settings", "get", ...SHOW_IME_SETTING])).trim()
  await run(ADB, ["-s", SERIAL, "shell", "settings", "put", ...SHOW_IME_SETTING, "1"])
  try {
    await maestro("terminal-keyboard-tap")
    await keyboardStaysDown("for a tap on the terminal or an extra key")
    await maestro("terminal-keyboard-show")
    await until("the keyboard the button raised", keyboardShown, IME_WAIT_MS)
    await maestro("terminal-keyboard-back")
    await keyboardStaysDown("after Back lowered it")
    await maestro("terminal-keyboard-show")
    await until("the keyboard the button raised again", keyboardShown, IME_WAIT_MS)
    await run(ADB, ["-s", SERIAL, "shell", "input", "keyevent", "KEYCODE_HOME"])
    await run(ADB, ["-s", SERIAL, "shell", "monkey", "-p", APP, "-c", LAUNCHER, "1"])
    await until("the app's activity to resume", resumed, RESUME_WAIT_MS)
    await keyboardStaysDown("as the app came back")
    await maestro("terminal-keyboard-type")
    // The field takes keys only once the tap's focus settled, else the line's first keys go missing.
    await keyboardStaysDown("for the tap that hands the screen the hardware keyboard")
    await run(ADB, ["-s", SERIAL, "shell", "input", "text", HARDWARE_LINE])
    await run(ADB, ["-s", SERIAL, "shell", "input", "keyevent", "KEYCODE_ENTER"])
    await maestro("terminal-keyboard-finish")
    await maestro("terminal-compose")
    await keyboardStaysDown("once the compose field closed")
    await maestro("terminal-select")
    await keyboardStaysDown("for a long press that selected text")
    await maestro("terminal-select-copy")
    await maestro("terminal-compose-finish")
  } finally {
    const restore = setting === UNSET ? ["delete", ...SHOW_IME_SETTING] : ["put", ...SHOW_IME_SETTING, setting]
    await run(ADB, ["-s", SERIAL, "shell", "settings", ...restore])
  }
}

/**
 * Streams the app's log, across every restart of its process, into the run's artifacts until `cleanup` stops it.
 * Reads from now on, so it holds this run's lines alone.
 */
async function streamLogcat() {
  const uid = new RegExp(`^package:${APP.replaceAll(".", "\\.")} uid:(\\d+)$`, "m").exec(await run(ADB, ["-s", SERIAL, "shell", "pm", "list", "packages", "-U", APP]))?.[1]
  if (!uid) throw new Error(`${APP} is not installed on ${SERIAL}`)
  const reader = child(ADB, ["-s", SERIAL, "logcat", "-v", "threadtime", "-T", "1", "--uid", uid])
  const file = createWriteStream(join(ROOT, LOGCAT_FILE))
  reader.stdout!.pipe(file)
  logcat = { process: reader, file }
}

/** The device's clock now, as `logcat -T` reads a time. */
async function deviceTime(): Promise<string> {
  return (await run(ADB, ["-s", SERIAL, "shell", "date", "+'%m-%d %H:%M:%S.000'"])).trim()
}

/** Kills the app, lets the turn go on, and checks that the dismissed card stays gone after process death. */
async function staysDismissed(how: string) {
  if (await card()) throw new Error(`${how} left the live card`)
  await killApp()
  const since = await deviceTime()
  await release()
  await until(`the card dismissed by ${how} to refuse its next push`, async () => (await run(ADB, ["-s", SERIAL, "logcat", "-d", "-T", since, "-s", "CaudraLive:I"])).includes(DISMISSED))
  if (await card()) throw new Error(`A card dismissed by ${how} came back after process death`)
}

/** The live card through process death, Unpin, a swipe, its Review action, and the end of a turn. */
async function liveFlows(maestroArgs: string[]) {
  const flow = (name: string, prompt = LIVE_PROMPT) => run(MAESTRO, [...maestroArgs, "-e", `LIVE_PROMPT_TEXT=${prompt}`, join(MOBILE, `e2e/${name}.yaml`)], true)
  // A swipe from the top edge sometimes opens the shade only to close it again, try after try, so the runner
  // opens the shade for every flow that checks it.
  const shadeFlow = async (name: string) => {
    await run(ADB, ["-s", SERIAL, "shell", "cmd", "statusbar", "expand-notifications"])
    return flow(name)
  }
  const start = async (prompt?: string) => {
    await flow("live-start", prompt)
    await shadeFlow("live-shade")
  }
  try {
    await start()
    await cardAt(1)
    await killApp()
    await release()
    await cardAt(2)
    await shadeFlow("live-unpin")
    await staysDismissed("Unpin")
    passed(UNPIN_CHECK)
    await release()
    await shadeFlow("live-finished")

    await start(LIVE_AGAIN_PROMPT)
    await cardAt(1)
    await killApp()
    await shadeFlow("live-swipe")
    await swipeCard()
    await staysDismissed("a swipe")
    passed(SWIPE_CHECK)
    await release()
    await release()
    await shadeFlow("live-finished")

    await start(LIVE_AGAIN_PROMPT)
    await cardAt(1)
    await shadeFlow("live-review")
    passed(REVIEW_CHECK)
    for (const progress of [1, 2, 3]) {
      await cardAt(progress)
      await release()
    }
    await until("the live card to end with its turn", async () => !(await card()))
    await shadeFlow("live-finished")
    passed(END_CHECK)
  } finally {
    console.log(liveSummary())
  }
}

async function install(apk: string) {
  console.log(`Installing ${apk}`)
  await run(ADB, ["-s", SERIAL, "install", "-r", apk])
}

/**
 * Takes the server out of the app's reach and changes the phone's network: Wi-Fi goes off, so the app moves to the
 * emulator's cellular network, and the tunnel that `adb reverse` gives the app to the server closes. The tunnel would
 * otherwise reach the server whatever network the phone is on. Returns what puts both back, which a caller runs in a
 * `finally`.
 */
async function goOffline(port: string): Promise<() => Promise<void>> {
  const wifiWasOn = (await run(ADB, ["-s", SERIAL, "shell", "settings", "get", "global", "wifi_on"])).trim() !== "0"
  await run(ADB, ["-s", SERIAL, "reverse", "--remove", port])
  await run(ADB, ["-s", SERIAL, "shell", "svc", "wifi", "disable"])
  return async () => {
    await run(ADB, ["-s", SERIAL, "reverse", port, port])
    if (wifiWasOn) await run(ADB, ["-s", SERIAL, "shell", "svc", "wifi", "enable"])
  }
}

/** Revokes the camera so the pair screen asks for it again, then puts back the access it had. */
async function withoutCamera(check: () => Promise<unknown>) {
  const granted = (await run(ADB, ["-s", SERIAL, "shell", "dumpsys", "package", APP])).includes(`${CAMERA}: granted=true`)
  await run(ADB, ["-s", SERIAL, "shell", "pm", "revoke", APP, CAMERA])
  await run(ADB, ["-s", SERIAL, "shell", "pm", "clear-permission-flags", APP, CAMERA, "user-set", "user-fixed"])
  try {
    await check()
  } finally {
    if (granted) await run(ADB, ["-s", SERIAL, "shell", "pm", "grant", APP, CAMERA])
  }
}

/**
 * Opens `path` in the app. Starting an activity preserves existing pairings and does not force-stop push receivers,
 * but it leaves open a notification shade that a failed flow left over it, so that closes first.
 */
async function openApp(path: string) {
  await run(ADB, ["-s", SERIAL, "shell", "cmd", "statusbar", "collapse"])
  await run(ADB, ["-s", SERIAL, "shell", "am", "start", "-a", "android.intent.action.VIEW", "-d", `${SCHEME}://${path}`, APP])
}

let stopping: Promise<void> | undefined
const stop = () => stopping ??= cleanup()
for (const signal of ["SIGINT", "SIGTERM"] as const) process.once(signal, () => { void stop().finally(() => process.exit(1)) })

try {
  await chmod(ROOT, 0o700)
  await mkdir(PROJECT)
  for (const directory of [env.XDG_CONFIG_HOME, env.XDG_STATE_HOME, env.XDG_DATA_HOME, env.XDG_CACHE_HOME]) {
    await mkdir(directory, { mode: 0o700 })
  }
  const config = join(env.XDG_CONFIG_HOME, NAMESPACE)
  await mkdir(config, { mode: 0o700 })
  await copyFile(process.env.CAUDRA_BIN ?? resolve(MOBILE, "../target/debug/caudra"), BINARY)
  await writeFile(join(PROJECT, "fixture.txt"), "Hello from the local fixture.\n")
  const receiptHead = await prepareReceipt()
  await writeFile(join(config, "caudra.toml"), `version = 7\n[provider]\ndefault_model = "scripted/scripted"\nallowed_models = ["scripted/*"]\n[models]\nrefresh = false\n[telemetry]\nenabled = false\n[ui]\ndefault_mode = "build"\n[decisions.features]\ncontent_screening = "shadow"\nskill_suggestions = "shadow"\ncode_suggestions = "off"\n`)
  await writeFile(join(config, "permissions.toml"), `version = 2\n[file_write]\nask = true\n`)
  await writeFile(join(config, "providers.toml"), `version = 1\n[scripted]\nprotocol = "openai"\nbase_url = "http://127.0.0.1:${model.port}/v1"\napi_key = "local-test-only"\ndiscover_models = false\n[[scripted.models]]\nid = "scripted"\ncontext_window = 128000\nmax_output_tokens = 4096\nsupports_thinking = true\n[decisions.${DECISIONS_ENDPOINT}]\nprotocol = "openai"\nbase_url = "http://127.0.0.1:${model.port}/v1"\n`)
  const server = child(BINARY, ["serve", "--port", "0", "--no-plugins"])
  server.stderr!.on("data", (chunk) => { void appendFile(join(ROOT, "server.log"), chunk) })
  const origin = await ready(server)
  const { session, token, appRun, card, linkedCheckout } = await seed(origin)
  const port = `tcp:${new URL(origin).port}`
  await run(ADB, ["-s", SERIAL, "reverse", "--no-rebind", port, port])
  reversed.push(port)
  if (PREVIOUS_APK) await install(PREVIOUS_APK)
  else if (APK) await install(APK)
  await streamLogcat()
  if (APP.endsWith(".debug")) {
    const mappings = await run(ADB, ["-s", SERIAL, "reverse", "--list"])
    if (!mappings.includes(`${METRO_PORT} ${METRO_PORT}`)) {
      await run(ADB, ["-s", SERIAL, "reverse", "--no-rebind", METRO_PORT, METRO_PORT])
      reversed.push(METRO_PORT)
    }
    await freshBundle()
  }
  const values = {
    APP_ID: APP, PAIRING_LINK: await pairingLink(), SESSION_ID: session, QUEUE_CARD: card,
    RECEIPT_CHECKS: `${NOTES.checks}: ${NOTES.stale} · ${NOTES.edits}`, RECEIPT_HEAD: receiptHead,
    RECEIPT_FILE_LABEL: `${RECEIPT_FILE} · unstaged`, HUNK_LABEL: `${NOTES.fix} for ${RECEIPT_FILE} at line 1`,
    CHAT_PROMPT: IMAGE_PROMPT, CHAT_REPLY: IMAGE_REPLY,
    BTW_QUESTION, BTW_ANSWER,
    PERMISSION_PROMPT: NODE_PROMPT, PERMISSION_REPLY: NODE_REPLY, TWO_LINE_PROMPT, TWO_LINE_FIRST, TWO_LINE_SECOND, TWO_LINE_REPLY, PLAN_READY_PROMPT, PLAN_READY_REPLY, PLAN_READY_DONE,
    CHILDREN_PROMPT, CHILDREN_REPLY, CHILD_A_LABEL, CHILD_A_STARTED, CHILD_A_WAIT, CHILD_B_LABEL, CHILD_B_STARTED, CHILD_B_WAIT, CHILD_B_DONE, CHILD_GUIDE, CHILD_GUIDED_REPLY, GUIDANCE_SENT,
    BATCH_CHILDREN_PROMPT, BATCH_CHILDREN_REPLY, BATCH_CHILD_A_LABEL, BATCH_CHILD_B_LABEL, BATCH_CHILD_B_DONE,
    SHELL_VIEW_PROMPT, SHELL_VIEW_REPLY, SHELL_VIEW_FIRST, SHELL_VIEW_SECOND, SHELL_MOVE_PROMPT, SHELL_MOVE_STARTED, SHELL_MOVE_REPLY,
    SHELL_CHILD_PROMPT, SHELL_CHILD_REPLY, SHELL_CHILD_LABEL, SHELL_CHILD_OUTPUT, SHELL_CHILD_DONE,
    QUEUE_HOLD_PROMPT, QUEUE_HOLD_STATUS, QUEUE_HOLD_DONE, QUEUE_DRAFT, QUEUE_PROMPT, QUEUE_REPLY, DIFF_PROMPT, DIFF_BEFORE, DIFF_AFTER, DIFF_REPLY,
    DECISION_PROMPT, DECISION_REPLY, MARKDOWN_PROMPT: PHONE_MARKDOWN_PROMPT, MARKDOWN_REPLY: W8B_REPLY,
    HOLD_PROMPT, HOLD_STATUS, HOLD_DONE, RESUME_PROMPT, RESUME_STATUS, RESUME_DONE, HANDOFF_PROMPT, HANDOFF_STATUS, HANDOFF_DONE, UPGRADE_PROMPT, UPGRADE_REPLY, UNREACHABLE_NOTE: CONNECTION_NOTES.unreachable, LIVE_FIRST, LIVE_DONE, NEW_SESSION_PROMPT: SMOKE_PROMPT, NEW_SESSION_REPLY: SMOKE_REPLY, MODEL_ORIGIN: `http://127.0.0.1:${model.port}`,
    APPS_TALLY: TALLY_APP, APPS_LEDGER: LEDGER_APP, APPS_SEARCH, APPS_MISS, APPS_READ_TOOL: READ_TOOL, APPS_RUN: appRun,
    SHARE_TEXT, LINK_PROMPT, SERVER_LABEL, HUB_LABEL, PROMPT_LINK: `${SCHEME}://new?prompt=${encodeURIComponent(LINK_PROMPT)}`,
  }
  console.log(`Mobile e2e on ${SERIAL}; artifacts: ${ROOT}`)
  await openApp("/pair")
  const maestroArgs = ["--device", SERIAL, "test", "--debug-output", ROOT, ...Object.entries(values).flatMap(([key, value]) => ["-e", `${key}=${value}`])]
  const maestro = (name: string) => run(MAESTRO, [...maestroArgs, join(MOBILE, `e2e/${name}.yaml`)], true)
  try {
    await maestro("pairing")
    await until("the app's push subscription on the server", () => pushSubscribed(origin, token), PUSH_WAIT_MS)
    if (PREVIOUS_APK && APK) {
      await maestro("upgrade-before")
      const restore = await goOffline(port)
      try {
        await maestro("upgrade-hold")
        await install(APK)
        await launch("/")
        await maestro("upgrade-after")
      } finally {
        await restore()
      }
      await maestro("upgrade-sent")
      await openApp("/")
    }
    await maestro("flow")
    await maestro("full-screen-enter")
    await fullScreenBars()
    await maestro("full-screen-return")
    await barsShown(true, "once full screen ends")
    await maestro("process-death-start")
    await killApp()
    await launch("/")
    await maestro("process-death-finish")
    await maestro("terminal-restore-start")
    await killApp()
    await launch("/")
    await maestro("terminal-restore-finish")
    await maestro("terminal-switch")
    await maestro("terminal-osc")
    await maestro("terminal-sideways")
    await maestro("home-terminal")
    await terminalKeyboard(maestro)
    await maestro("handoff-start")
    const restore = await goOffline(port)
    try {
      await maestro("offline")
      await release()
    } finally {
      await restore()
    }
    await maestro("handoff-finish")
    await liveFlows(maestroArgs)
    // The last live flow leaves a chat open, with its composer focused, so Back would only close the keyboard.
    await openApp("/")
    await maestro("push-channel")
    await maestro("notification-check")
    await run(ADB, ["-s", SERIAL, "shell", "cmd", "statusbar", "expand-notifications"])
    await maestro("notification-check-shade")
    await openApp("/")
    await maestro("server-name")
    await maestro("incognito")
    await maestro("new-session")
    const checkout = await until("the queue card to link its new checkout", linkedCheckout)
    const branch = (await run("git", ["-C", checkout, "branch", "--show-current"])).trim()
    if (branch !== "mobile-review") throw new Error(`The card started in ${branch} instead of mobile-review`)
    await mkdir(join(PROJECT, dirname(CHART_FILE)))
    await copyFile(CHART_SOURCE, join(PROJECT, CHART_FILE))
    await maestro("markdown")
    // The active decision endpoint applies to sessions started after it changes, so decisions.yaml starts one.
    await run(BINARY, ["decisions", "use", DECISIONS_ENDPOINT])
    try {
      await maestro("decisions")
    } finally {
      await run(BINARY, ["decisions", "use", DECISIONS_OFF])
    }
    // Maestro cannot send a share, so another app's share comes from adb before the flow that answers it.
    await run(ADB, ["-s", SERIAL, "shell", "am", "start", "-a", "android.intent.action.SEND", "-t", "text/plain", "--es", "android.intent.extra.TEXT", SHARE_TEXT, APP])
    await maestro("share")
    await withoutCamera(async () => {
      await launch("/pair")
      await maestro("qr-denied")
    })
  } finally {
    await openApp("/")
    await maestro("cleanup").catch(() => {
      console.error(`Could not forget the test pairing. Remove ${new URL(origin).host} in the app's settings.`)
    })
  }
} finally {
  await stop()
}
