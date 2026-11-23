import { expect, test, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile, rm, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { startSession } from "./actions"
import { CHILD_A_LABEL, CHILD_A_WAIT, CHILD_B_LABEL, CHILD_B_WAIT, CHILDREN_PROMPT, CHILDREN_REPLY, SHELL_REVEAL_BACKGROUND, SHELL_REVEAL_PROMPT, SHELL_REVEAL_RELEASE, SHELL_REVEAL_REPLY } from "./model"
import { closeConversation, shoot, stopFromCard } from "./timeline"
import { AUTOMATION_CONTROL, AUTOMATION_FEATURE, AUTOMATION_FIRED } from "../client/src/acp/controls"
import { STOP_TASK } from "../client/src/chat/children/words"
import { AUTOMATIONS_LABEL } from "../client/src/controls/model"
import { ACTIVITY_TITLE, failedText, RUNNING_LABEL, runningText, SHELLS_LABEL, WAITING_LABEL } from "../src/status/activity-chips"

const ACP_SOCKET = /\/api\/acp\?/
const SHOTS = "activity-chips"
const TASKS_PANEL = "tasks"
const ASK_ID = 900_001
const ASK_TITLE = "Run rm -rf build"
const FIRE_ID = "activity-fire-1"
const NARROW = { width: 820, height: 900 }
const ARMED = [{ name: "nightly", description: "Runs the suite at night", armed: { at: 1 }, status: "idle" }]

interface Runtime {
  binary: string
  project: string
  env: Record<string, string>
  modelOrigin: string
}

interface ActivityWindow extends Window {
  activitySocket: WebSocket
}

/** The ACP socket with automations offered and answered here, and answers to asks this spec sends kept from the
 * server. */
async function fakeAutomations(page: Page) {
  await page.addInitScript(() => {
    const NativeSocket = WebSocket
    window.WebSocket = class extends NativeSocket {
      constructor(url: string | URL, protocols?: string | string[]) {
        super(url, protocols)
        if (String(url).includes("/api/acp?")) (window as unknown as ActivityWindow).activitySocket = this
      }
    }
  })
  await page.routeWebSocket(ACP_SOCKET, (socket) => {
    const server = socket.connectToServer()
    socket.onMessage((message) => {
      const frame = JSON.parse(String(message))
      if (frame.id === ASK_ID) return
      if (frame.method === AUTOMATION_CONTROL) {
        socket.send(JSON.stringify({ jsonrpc: "2.0", id: frame.id, result: { kind: "automations", detail: ARMED } }))
        return
      }
      server.send(String(message))
    })
    server.onMessage((message) => {
      const frame = JSON.parse(String(message))
      const features = frame.result?._meta?.caudra?.features
      if (frame.result?.sessionId && Array.isArray(features)) features.push(AUTOMATION_FEATURE)
      socket.send(JSON.stringify(frame))
    })
  })
}

/** Hands `frame` to the page as its live ACP socket received it, as `chat-prefill.pw.ts` does. */
const told = (page: Page, frame: unknown) =>
  page.evaluate((data) => (window as unknown as ActivityWindow).activitySocket.dispatchEvent(new MessageEvent("message", { data })), JSON.stringify(frame))

/** Signs in, starts a session and gives its id. */
async function signIn(page: Page, runtime: Runtime): Promise<string> {
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  return decodeURIComponent((await startSession(page, runtime.project)).split("/").at(-1)!)
}

/** Asserts `one` and `other` share no pixel. */
async function apart(one: Locator, other: Locator) {
  const [a, b] = [(await one.boundingBox())!, (await other.boundingBox())!]
  expect(a.y + a.height <= b.y || b.y + b.height <= a.y || a.x + a.width <= b.x || b.x + b.width <= a.x).toBe(true)
}

/** Opens the chip `chip` on a wide lane, or else the sheet of the one chip a phone shows, and gives where its rows are. */
async function openActivity(page: Page, phone: boolean, chip: string): Promise<Page | Locator> {
  if (!phone) {
    await page.getByTestId(chip).click()
    return page
  }
  await page.getByTestId("activity-summary").click()
  const sheet = page.getByTestId("activity-sheet")
  await expect(sheet).toBeVisible()
  return sheet
}

test("running and asking subagents and the automations show as chips that open what they count", async ({ page, request }, info) => {
  test.setTimeout(150_000)
  const phone = info.project.use.isMobile === true
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  await fakeAutomations(page)
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const modelLog = join(process.env.E2E_ARTIFACTS!, "model.jsonl")
  const modelStart = (await readFile(modelLog, "utf8").catch(() => "")).length
  const modelReached = (text: string) =>
    expect.poll(async () => (await readFile(modelLog, "utf8").catch(() => "")).slice(modelStart).includes(JSON.stringify(text)), { timeout: 30_000 }).toBe(true)
  const row = page.getByTestId("activity-row")
  const summary = page.getByTestId("activity-summary")
  try {
    const sessionId = await signIn(page, runtime)
    if (phone) await expect(summary).toHaveText(ACTIVITY_TITLE)
    else await expect(page.getByTestId("activity-chip-automations")).toHaveText(`${AUTOMATIONS_LABEL}1`)

    await page.getByTestId("prompt").fill(CHILDREN_PROMPT)
    await page.getByTestId("send").click()
    await modelReached(CHILD_A_WAIT)
    await modelReached(CHILD_B_WAIT)
    const running = page.getByTestId("activity-chip-running")
    if (phone) await expect(summary).toContainText(runningText(2))
    else await expect(running).toHaveText(`${RUNNING_LABEL}2`)
    await shoot(page, info, SHOTS, "01-running", row)

    const agents = (await openActivity(page, phone, "activity-chip-running")).getByTestId("activity-agent")
    await expect(agents).toHaveCount(2)
    await expect(agents.filter({ hasText: CHILD_A_LABEL })).toHaveCount(1)
    await expect(agents.filter({ hasText: CHILD_B_LABEL })).toHaveCount(1)
    if (!phone) await shoot(page, info, SHOTS, "02-running-popover")
    const first = await agents.filter({ hasText: CHILD_A_LABEL }).getAttribute("data-child")
    await agents.filter({ hasText: CHILD_A_LABEL }).click()
    const view = page.locator(`[data-testid="child-view"][data-child="${first}"]`)
    await expect(view).toBeVisible()
    await closeConversation(view)

    await told(page, {
      jsonrpc: "2.0",
      id: ASK_ID,
      method: "session/request_permission",
      params: {
        sessionId,
        toolCall: { toolCallId: "activity-fake-call", title: ASK_TITLE, kind: "other", _meta: { caudra: { stage: "awaitingApproval", subagentId: first } } },
        options: [{ optionId: "allow", name: "Allow once", kind: "allow_once" }, { optionId: "reject", name: "Reject once", kind: "reject_once" }],
      },
    })
    if (phone) await expect(summary).toContainText(`${runningText(2)}1`)
    else await expect(page.getByTestId("activity-chip-waiting")).toHaveText(`${WAITING_LABEL}1`)
    const seat = page.getByTestId("attention-seat")
    await expect(seat).toContainText(ASK_TITLE)
    await apart(row, seat)
    await shoot(page, info, SHOTS, "03-waiting")
    const waiting = await openActivity(page, phone, "activity-chip-waiting")
    if (phone) await waiting.getByTestId("activity-waiting-child").click()
    await expect(view).toBeVisible()
    await shoot(page, info, SHOTS, "04-child-open")
    await closeConversation(view)
    if (!phone) {
      await page.setViewportSize(NARROW)
      await expect(running).toBeVisible()
      await apart(row, seat)
      await shoot(page, info, SHOTS, "05-narrow")
      await page.setViewportSize(info.project.use.viewport!)
    }

    await told(page, { jsonrpc: "2.0", method: "_caudra/event", params: { sessionId, runId: null, eventId: FIRE_ID, event: { type: AUTOMATION_FIRED, fire_id: FIRE_ID, status: "failed" } } })
    const failed = phone ? summary : page.getByTestId("activity-chip-automations")
    await expect(failed).toContainText(failedText(1))
    await shoot(page, info, SHOTS, "06-automation-failed", row)
    const automations = await openActivity(page, phone, "activity-chip-automations")
    if (phone) await automations.getByTestId("activity-automations-row").click()
    const controls = page.getByTestId("controls-panel")
    await expect(controls.getByRole("region", { name: AUTOMATIONS_LABEL })).toBeInViewport()
    await expect(failed).not.toContainText(failedText(1))
    await page.getByRole("button", { name: "Close session controls" }).click()

    await request.post(`${runtime.modelOrigin}/release`)
    await expect(page.getByText(CHILDREN_REPLY, { exact: true })).toBeVisible()
    await expect(running).toHaveCount(0)
    expect(errors).toEqual([])
  } finally {
    await request.post(`${runtime.modelOrigin}/release`)
  }
})

test("running shells show as a chip whose rows name each one's mode and open it", async ({ page }, info) => {
  const phone = info.project.use.isMobile === true
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const release = join(runtime.project, SHELL_REVEAL_RELEASE)
  const background = page.getByTestId("background-task").filter({ hasText: SHELL_REVEAL_BACKGROUND })
  const reply = page.getByText(SHELL_REVEAL_REPLY, { exact: true })
  try {
    await signIn(page, runtime)
    await page.getByTestId("prompt").fill(SHELL_REVEAL_PROMPT)
    await page.getByTestId("send").click()
    await expect(background).toBeVisible()
    if (phone) await expect(page.getByTestId("activity-summary")).toContainText(runningText(2))
    else await expect(page.getByTestId("activity-chip-shells")).toHaveText(`${SHELLS_LABEL}2`)
    const task = new URL((await background.getByRole("link").getAttribute("href"))!, page.url()).searchParams.get("task")
    const shells = (await openActivity(page, phone, "activity-chip-shells")).getByTestId("activity-shell")
    await expect(shells).toHaveCount(2)
    await expect(shells.locator('[data-mode="foreground"]')).toHaveCount(1)
    const backgroundRow = shells.filter({ has: page.locator('[data-mode="background"]') })
    await expect(backgroundRow).toContainText(SHELL_REVEAL_BACKGROUND)
    await shoot(page, info, SHOTS, phone ? "07-shells-sheet" : "07-shells-popover")
    await backgroundRow.click()
    await expect(background).toBeInViewport()
    if (!phone) {
      await expect(page.getByTestId("orchestration-panel")).toBeVisible()
      const search = new URL(page.url()).searchParams
      expect([search.get("panel"), search.get("task")]).toEqual([TASKS_PANEL, task])
    }
    await writeFile(release, "")
    await expect(reply).toBeVisible()
    if (phone) await expect(page.getByTestId("activity-summary")).toContainText(runningText(1))
    else await expect(page.getByTestId("activity-chip-shells")).toHaveText(`${SHELLS_LABEL}1`)
  } finally {
    // The foreground loop must see the release before it is removed, or it polls for the rest of the run.
    await writeFile(release, "")
    await expect(reply).toBeVisible().catch(() => undefined)
    await stopFromCard(background, STOP_TASK).catch(() => undefined)
    await rm(release, { force: true })
  }
})
