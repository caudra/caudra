import { test, expect, type Locator, type Page, type TestInfo } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import {
  PLAN_WAIT_CHILD_DONE,
  PLAN_WAIT_CHILD_WAIT,
  PLAN_WAIT_FREED_PROMPT,
  PLAN_WAIT_FREED_REPLY,
  PLAN_WAIT_PROMPT,
  PLAN_WAIT_QUEUE_PROMPT,
  PLAN_WAIT_QUEUE_REPLY,
  PLAN_WAIT_STARTED,
  PLAN_WAIT_STOP_PROMPT,
  PLAN_WAIT_STOP_REPLY,
} from "./model"
import { trayRows } from "./queue"
import { PLAN_MODE, switchMode } from "./settings"
import { shoot } from "./timeline"
import { PLAN_CHOICE_TEXTS, SESSION_CANCEL } from "../src/acp/controls"
import { ACTION_LABELS, MODE_NAMES, ROW_MENU_LABEL, STOP_WORK_LABEL, WAITS_FOR_WORK_TEXT } from "../src/composer/lanes"
import { pendingModeText } from "../src/controls/model"

const PENDING = pendingModeText({ selected: PLAN_MODE, inForce: MODE_NAMES.build })
const ADMISSION = "_caudra/queue/admission"
/** The plain ACP cancel, which the page sends as a notification. */
const PLAIN_CANCEL = "session/cancel"
const SHOTS = "stage3-plan-wait"
/** What the session tells the model on a run in Plan. */
const PLAN_REMINDER = "Plan mode ACTIVE"
const exec = promisify(execFile)

interface Runtime {
  binary: string
  project: string
  env: Record<string, string>
  modelOrigin: string
}

interface Sent {
  method: string
  params: { id?: number; admission?: string }
  error?: unknown
}

interface ModelRequest {
  turn: { text?: string }
  userMessages: { content?: unknown }[]
}

/** Every request and notification the page sent, with a request's error once the server answered. */
function recordRequests(page: Page): Sent[] {
  const sent: Sent[] = []
  page.on("websocket", (socket) => {
    const byId = new Map<unknown, Sent>()
    socket.on("framesent", ({ payload }) => {
      const frame = JSON.parse(payload.toString())
      if (frame.method === undefined) return
      const request = { method: frame.method, params: frame.params }
      if (frame.id !== undefined) byId.set(frame.id, request)
      sent.push(request)
    })
    socket.on("framereceived", ({ payload }) => {
      const frame = JSON.parse(payload.toString())
      const request = frame.method === undefined ? byId.get(frame.id) : undefined
      if (request && frame.error) request.error = frame.error
    })
  })
  return sent
}

/** The model requests made since `start` bytes into the scripted model's log. */
async function modelRequests(start: number): Promise<ModelRequest[]> {
  const log = await readFile(join(process.env.E2E_ARTIFACTS!, "model.jsonl"), "utf8").catch(() => "")
  return log.slice(start).split("\n").filter(Boolean).map((line) => JSON.parse(line))
}

async function modelLogLength(): Promise<number> {
  return (await readFile(join(process.env.E2E_ARTIFACTS!, "model.jsonl"), "utf8").catch(() => "")).length
}

/** Logs in, opens a new session on a git project of its own, starts a
 * background child that holds its model request, and waits for the parent's
 * turn to end with the child still working. */
async function withBackgroundWork(page: Page, info: TestInfo, runtime: Runtime, name: string) {
  const project = join(runtime.project, `${name}-${info.project.name}`)
  await mkdir(project, { recursive: true })
  await writeFile(join(project, "fixture.txt"), "Plan wait fixture.\n")
  await exec("git", ["init", "-b", `${name}-test`], { cwd: project, env: runtime.env })
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  if (!(await page.getByTestId("cwd").isVisible())) await page.getByText("Advanced directory", { exact: true }).click()
  await page.getByTestId("cwd").fill(project)
  await page.getByTestId("new-session").click()
  const start = await modelLogLength()
  const input = page.getByTestId("prompt")
  await input.fill(PLAN_WAIT_PROMPT)
  await input.press("Enter")
  await expect(page.getByText(PLAN_WAIT_STARTED, { exact: true })).toBeVisible()
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
  await expect.poll(async () => (await modelRequests(start)).some((request) => request.turn.text === PLAN_WAIT_CHILD_WAIT)).toBe(true)
}

/** Sends `text` in Plan behind the background work and answers the Plan choice with `choice`. */
async function sendInPlan(page: Page, text: string, choice: string) {
  const input = page.getByTestId("prompt")
  await input.fill(text)
  await input.press("Enter")
  const dialog = page.getByRole("dialog", { name: PLAN_CHOICE_TEXTS.title, exact: true })
  await dialog.getByRole("button", { name: choice, exact: true }).click()
  await expect(dialog).toHaveCount(0)
  await expect(input).toHaveValue("")
}

/** The tray row of the waiting prompt `text`. */
async function waitingRow(page: Page, phone: boolean, text: string) {
  return (await trayRows(page, phone)).filter({ has: page.getByTestId("queue-row-text").getByText(text, { exact: true }) })
}

/** Closes the sheet a phone shows the tray in. */
async function closeTray(page: Page, phone: boolean) {
  if (!phone) return
  await page.keyboard.press("Escape")
  await expect(page.getByRole("dialog", { name: /^Queue/ })).toHaveCount(0)
}

/** Opens `row`'s menu, checks it offers each of `offered` and none of `withheld`, and closes it again. */
async function checkMenu(page: Page, row: Locator, offered: string[], withheld: string[]) {
  await row.getByRole("button", { name: ROW_MENU_LABEL, exact: true }).click()
  const action = (name: string) => page.getByRole("menuitem", { name, exact: true })
  for (const name of offered) await expect(action(name)).toBeVisible()
  for (const name of withheld) await expect(action(name)).toHaveCount(0)
  await page.keyboard.press("Escape")
  await expect(page.getByRole("menuitem")).toHaveCount(0)
}

function textOf(message: { content?: unknown }): string {
  return typeof message.content === "string" ? message.content : JSON.stringify(message.content ?? "")
}

function says(request: ModelRequest, text: string): boolean {
  return request.userMessages.some((message) => textOf(message).includes(text))
}

/** Checks the run that answered `reply` ran in Plan, and that the background
 * child, held until then, never finished on its own. */
async function ranInPlanOverStoppedWork(start: number, reply: string) {
  const requests = await modelRequests(start)
  expect(requests.filter((request) => request.turn.text === reply).map((request) => says(request, PLAN_REMINDER))).toEqual([true])
  expect(requests.filter((request) => request.turn.text === PLAN_WAIT_CHILD_DONE)).toEqual([])
}

test("a switch into Plan waits for background work, shows the mode in force through a reload, and a queued Plan prompt runs after the report", async ({ page }, info) => {
  test.setTimeout(120_000)
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const phone = info.project.name === "phone"
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  try {
    await withBackgroundWork(page, info, runtime, "plan-wait-queue")
    const pending = page.getByTestId("mode-pending")
    await expect(pending).toHaveCount(0)
    await switchMode(page, PLAN_MODE)
    await expect(pending).toHaveText(PENDING)
    await shoot(page, info, SHOTS, "00-pending", page.locator("form").filter({ has: pending }))
    await page.reload()
    await expect(pending).toHaveText(PENDING)

    const start = await modelLogLength()
    await sendInPlan(page, PLAN_WAIT_QUEUE_PROMPT, PLAN_CHOICE_TEXTS.queue)
    const row = await waitingRow(page, phone, PLAN_WAIT_QUEUE_PROMPT)
    await expect(row.locator(".queue-row-meta")).toContainText(WAITS_FOR_WORK_TEXT)
    await checkMenu(page, row, [STOP_WORK_LABEL], [ACTION_LABELS.replace])
    await shoot(page, info, SHOTS, "01-waiting")
    await closeTray(page, phone)

    await page.request.post(`${runtime.modelOrigin}/release`)
    await expect(page.getByText(PLAN_WAIT_QUEUE_REPLY, { exact: true })).toBeVisible()
    await expect(pending).toHaveCount(0)
    await expect(page.getByTestId("owner-queued-prompt")).toHaveCount(0)
    const requests = await modelRequests(start)
    const report = requests.findIndex((request) => says(request, PLAN_WAIT_CHILD_DONE))
    const planned = requests.findIndex((request) => request.turn.text === PLAN_WAIT_QUEUE_REPLY)
    expect(report).toBeGreaterThanOrEqual(0)
    expect(says(requests[report], PLAN_REMINDER)).toBe(false)
    expect(planned).toBeGreaterThan(report)
    expect(says(requests[planned], PLAN_REMINDER)).toBe(true)
    expect(errors).toEqual([])
  } finally {
    await page.request.post(`${runtime.modelOrigin}/release`)
  }
})

test("a Plan prompt sent with Stop stops the background work and runs", async ({ page }, info) => {
  test.setTimeout(120_000)
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  try {
    await withBackgroundWork(page, info, runtime, "plan-wait-stop")
    const start = await modelLogLength()
    await switchMode(page, PLAN_MODE)
    await expect(page.getByTestId("mode-pending")).toHaveText(PENDING)
    await sendInPlan(page, PLAN_WAIT_STOP_PROMPT, PLAN_CHOICE_TEXTS.stop)
    await expect(page.getByText(PLAN_WAIT_STOP_REPLY, { exact: true })).toBeVisible()
    await expect(page.getByTestId("mode-pending")).toHaveCount(0)
    await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
    await ranInPlanOverStoppedWork(start, PLAN_WAIT_STOP_REPLY)
    expect(errors).toEqual([])
  } finally {
    await page.request.post(`${runtime.modelOrigin}/release`)
  }
})

test("Stop work and run frees a waiting Plan prompt from work that never ends, and hides while the session is back in Build", async ({ page }, info) => {
  test.setTimeout(120_000)
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const phone = info.project.name === "phone"
  const sent = recordRequests(page)
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  try {
    await withBackgroundWork(page, info, runtime, "plan-wait-free")
    const start = await modelLogLength()
    await switchMode(page, PLAN_MODE)
    await sendInPlan(page, PLAN_WAIT_FREED_PROMPT, PLAN_CHOICE_TEXTS.queue)
    const pending = page.getByTestId("mode-pending")

    await switchMode(page, MODE_NAMES.build)
    await expect(pending).toHaveCount(0)
    let row = await waitingRow(page, phone, PLAN_WAIT_FREED_PROMPT)
    await expect(row.locator(".queue-row-meta")).not.toContainText(WAITS_FOR_WORK_TEXT)
    await checkMenu(page, row, [ACTION_LABELS.delete], [STOP_WORK_LABEL, ACTION_LABELS.replace])
    await closeTray(page, phone)

    await switchMode(page, PLAN_MODE)
    await expect(pending).toHaveText(PENDING)
    row = await waitingRow(page, phone, PLAN_WAIT_FREED_PROMPT)
    await row.getByRole("button", { name: ROW_MENU_LABEL, exact: true }).click()
    await page.getByRole("menuitem", { name: STOP_WORK_LABEL, exact: true }).click()
    await expect(page.getByText(PLAN_WAIT_FREED_REPLY, { exact: true })).toBeVisible()
    await expect(pending).toHaveCount(0)
    await expect(page.getByTestId("owner-queued-prompt")).toHaveCount(0)
    const admissions = sent.filter((request) => request.method === ADMISSION)
    expect(admissions).toHaveLength(1)
    expect(admissions[0]).toMatchObject({ params: { admission: "interrupt" } })
    expect(admissions[0].error).toBeUndefined()
    expect(sent.filter((request) => request.method === SESSION_CANCEL || request.method === PLAIN_CANCEL)).toEqual([])
    await ranInPlanOverStoppedWork(start, PLAN_WAIT_FREED_REPLY)
    expect(errors).toEqual([])
  } finally {
    await page.request.post(`${runtime.modelOrigin}/release`)
  }
})
