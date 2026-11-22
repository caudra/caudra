import { test, expect, type Page, type TestInfo } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { loggedEffects, startSession } from "./actions"
import {
  AFTER_COMPACT_PROMPT,
  AFTER_COMPACT_REPLY,
  CANCEL_PROMPT,
  CANCEL_STATUS,
  PLAN_QUEUE_PROMPT,
  PLAN_QUEUE_REPLY,
  PLAN_STOP_PROMPT,
  PLAN_STOP_REPLY,
  UNSCRIPTED_REPLY,
} from "./model"
import { dragRow, shownOnTop, trayRows } from "./queue"
import { chatAction, clickOutside } from "./menus"
import { PLAN_MODE, switchMode } from "./settings"
import { lastTurnMenu, shoot, textsInOrder } from "./timeline"
import {
  AUTOMATION_FEATURE,
  AUTOPILOT_FEATURE,
  BTW_NEW_THREAD_FEATURE,
  BTW_TASKS_FEATURE,
  CANCEL_FEATURE,
  COMPACT_FEATURE,
  COMPACT_PROMPT,
  GOAL_FEATURE,
  GOAL_STATE_FEATURE,
  LIVE_SWITCH_FEATURE,
  PLAN_CHOICE_CODE,
  PLAN_CHOICE_FEATURE,
  PLAN_CHOICE_KIND,
  PLAN_CHOICE_TEXTS,
  QUEUE_LANES_FEATURE,
  QUEUE_REFUSAL_TEXTS,
  RETRY_NOW_FEATURE,
  REVERT_FEATURE,
  REVERT_AT_FEATURE,
  SESSION_CANCEL,
  SESSION_REVERT,
  UNREVERT_FEATURE,
  WORKFLOW_FEATURE,
} from "../client/src/acp/controls"
import { MENU_LABELS, NEXT_LABEL } from "../client/src/composer/send-keys"
import { DENSITY_GROUP, DENSITY_LABELS, DENSITY_NOTES } from "../src/chat/density"
import { AUTOPILOT_LABEL, CLEAR_GOAL_LABEL, GOAL_CONDITION_LABEL, GOAL_STATUS } from "../client/src/controls/model"
import { CLEAR_GOAL_TITLE, GOAL_ACTIONS } from "../src/controls/model"

const NOT_OFFERED = [
  WORKFLOW_FEATURE,
  AUTOMATION_FEATURE,
]
const COMPACTED = "Context compacted"
const STOPPED = "Stopped."
const BEHIND_COMPACT = "Wait behind the compact."
const SHOTS = "p7-density"
const QUEUE_ORDER = ["_caudra/queue/place", "_caudra/queue/move"]
const SESSION_PROMPT = "session/prompt"
const PLAN_SHOTS = "stage2-plan-choice"
const BUILD_MODE = "Build"
const GOAL_SHOTS = "goal-controls"
const GOAL_CONDITION = "The fixture says goodbye."
const GOAL_SUMMARY = `Goal: ${GOAL_CONDITION}. ${GOAL_STATUS.waitingForTurn}`
/** How narrow the turn's activity may get beside the goal chip: about a dozen characters. */
const MIN_ACTIVITY_PX = 96
const exec = promisify(execFile)

interface Runtime {
  binary: string
  project: string
  env: Record<string, string>
  modelOrigin: string
}

interface Answered {
  method: string
  params: { at?: { messageId: string; role: string }; itemId?: string; mode?: string; _meta?: { caudra?: { runId?: number; messageId?: string; planChoice?: string } } }
  result?: { _meta?: { caudra?: { features?: string[]; cancel?: { status: string; runId?: number } } } }
  error?: { code: number; data?: { kind?: string } }
}

/** Every request the page sent that the server answered, with its answer. */
function recordAnswers(page: Page): Answered[] {
  const answered: Answered[] = []
  page.on("websocket", (socket) => {
    const sent = new Map<unknown, { method: string; params: Answered["params"] }>()
    socket.on("framesent", ({ payload }) => {
      const frame = JSON.parse(payload.toString())
      if (frame.method && frame.id !== undefined) sent.set(frame.id, frame)
    })
    socket.on("framereceived", ({ payload }) => {
      const frame = JSON.parse(payload.toString())
      const request = frame.method === undefined ? sent.get(frame.id) : undefined
      if (request) answered.push({ method: request.method, params: request.params, result: frame.result, error: frame.error })
    })
  })
  return answered
}

async function holdRun(page: Page, prompt: string, runs: number) {
  const input = page.getByTestId("prompt")
  await input.fill(prompt)
  await expect(page.getByTestId("send")).toBeEnabled()
  await input.press("Enter")
  await expect(page.getByText(CANCEL_STATUS, { exact: true })).toHaveCount(runs)
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "true")
}

/** Presses Stop and returns the run its cancel named, once the server
 * answered that it cancelled exactly that run. */
async function stopRun(page: Page, answered: Answered[]): Promise<number> {
  const before = answered.filter((entry) => entry.method === SESSION_CANCEL).length
  await page.getByTestId("stop").click()
  await expect.poll(() => answered.filter((entry) => entry.method === SESSION_CANCEL).length).toBe(before + 1)
  const cancel = answered.filter((entry) => entry.method === SESSION_CANCEL)[before]
  const runId = cancel.params._meta?.caudra?.runId
  expect(runId).toEqual(expect.any(Number))
  expect(cancel.result?._meta?.caudra?.cancel).toEqual({ status: "cancelled", runId })
  expect((await loggedEffects(page, "CancelRun")).at(-1)).toMatchObject({ runId })
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
  return runId!
}

/** Logs in and opens a new session on a git project of its own named `name`. */
async function openSession(page: Page, info: TestInfo, runtime: Runtime, name: string) {
  const project = join(runtime.project, `${name}-${info.project.name}`)
  await mkdir(project, { recursive: true })
  await writeFile(join(project, "fixture.txt"), "Fenced stop fixture.\n")
  await exec("git", ["init", "-b", `${name}-test`], { cwd: project, env: runtime.env })
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, project)
}

test("a server session offers only its own controls, fences Stop to the seen run and compacts", async ({ page }, info) => {
  test.setTimeout(120_000)
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const answered = recordAnswers(page)
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  try {
    await openSession(page, info, runtime, "controls")
    const input = page.getByTestId("prompt")
    const phone = info.project.name === "phone"

    const features = answered.find((entry) => entry.method === "session/new")?.result?._meta?.caudra?.features ?? []
    expect(features).toEqual(
      expect.arrayContaining([CANCEL_FEATURE, COMPACT_FEATURE, QUEUE_LANES_FEATURE, AUTOPILOT_FEATURE, GOAL_FEATURE, LIVE_SWITCH_FEATURE, RETRY_NOW_FEATURE, REVERT_FEATURE, UNREVERT_FEATURE, BTW_TASKS_FEATURE, BTW_NEW_THREAD_FEATURE]),
    )
    expect(features.filter((feature) => NOT_OFFERED.includes(feature))).toEqual([])
    await chatAction(page, "open-controls", phone)
    await expect(page.getByRole("button", { name: AUTOPILOT_LABEL, exact: true })).toHaveAttribute("aria-pressed", "false")
    await expect(page.getByLabel(GOAL_CONDITION_LABEL)).toBeVisible()
    const density = page.getByRole("radiogroup", { name: DENSITY_GROUP })
    const timeline = page.getByTestId("timeline")
    await expect(density.getByRole("radio", { name: DENSITY_LABELS.auto })).toBeChecked()
    await density.getByRole("radio", { name: DENSITY_LABELS.compact }).click()
    await expect(timeline).toHaveAttribute("data-density", "compact")
    await expect(page.getByText(DENSITY_NOTES.compact, { exact: true })).toBeVisible()
    await shoot(page, info, SHOTS, "02-density", page.getByTestId("controls-panel"))
    await page.reload()
    await expect(timeline).toHaveAttribute("data-density", "compact")
    await chatAction(page, "open-controls", phone)
    await density.getByRole("radio", { name: DENSITY_LABELS.auto }).click()
    await expect(timeline).toHaveAttribute("data-density", "auto")
    const closeControls = page.getByRole("button", { name: "Close session controls", exact: true })
    await closeControls.click()
    const controls = page.getByTestId("controls-panel")
    await expect(controls).toHaveCount(0)
    await chatAction(page, "open-controls", phone)
    await page.getByTestId("controls-body").evaluate((body) => body.scrollTo(0, body.scrollHeight))
    await expect(closeControls).toBeInViewport()
    await clickOutside(page, controls)

    await holdRun(page, CANCEL_PROMPT, 1)
    const first = await stopRun(page, answered)
    await (await lastTurnMenu(page)).click()
    expect(features).toContain(REVERT_AT_FEATURE)
    await page.getByRole("menuitem", { name: "Revert…", exact: true }).click()
    const revert = page.getByRole("dialog", { name: "Revert to before this prompt?", exact: true })
    await revert.getByLabel("Restore", { exact: true }).selectOption("files")
    await revert.getByRole("button", { name: "Revert", exact: true }).click()
    await expect.poll(() => answered.filter((entry) => entry.method === SESSION_REVERT).length).toBe(1)
    const restored = answered.find((entry) => entry.method === SESSION_REVERT)!
    expect(restored.params).toMatchObject({ at: { messageId: expect.stringMatching(/^msg_/), role: "user" }, mode: "files" })
    expect(restored.params).not.toHaveProperty("itemId")
    await revert.locator('[data-slot="dialog-footer"]').getByRole("button", { name: "Close", exact: true }).click()
    await expect(revert).toHaveCount(0)

    await holdRun(page, `${CANCEL_PROMPT} Once more.`, 2)
    await expect(page.getByTestId("send")).toHaveText(NEXT_LABEL)
    await input.fill(BEHIND_COMPACT)
    await page.getByTestId("send-menu").click()
    await expect(page.getByRole("menuitem")).toHaveText([new RegExp(`^${MENU_LABELS.guide}`), new RegExp(`^${MENU_LABELS.replace}`)])
    await page.keyboard.press("Escape")
    await expect(page.getByTestId("send-menu")).toBeFocused()
    await input.fill(COMPACT_PROMPT)
    await input.press("Escape")
    await input.press("Enter")
    await expect(input).toHaveValue("")
    await input.fill(BEHIND_COMPACT)
    await input.press("Enter")
    const queued = await trayRows(page, phone)
    await expect(queued).toHaveCount(2)
    const [compact, behind] = [COMPACT_PROMPT, BEHIND_COMPACT].map((text) =>
      queued.filter({ has: page.getByTestId("queue-row-text").getByText(text, { exact: true }) })
    )
    await expect(compact).toHaveAttribute("data-lane", "compact")
    await expect(compact.locator(".queue-grip[data-draggable]")).toHaveCount(0)
    await behind.focus()
    await page.keyboard.press("Alt+ArrowUp")
    await dragRow(page, phone, behind, compact, async () => {
      await expect(page.locator(".queue-list[data-sorting]")).toHaveCount(1)
      await expect(page.locator("[data-queue-section][data-drop-target]")).toHaveCount(0)
      await expect(page.getByTestId("queue-drop-slot")).toHaveCount(0)
      await expect(compact).toHaveCSS("transform", "none")
      await expect.poll(() => shownOnTop(behind.getByTestId("queue-row-text"))).toBe(true)
      await expect(behind.getByTestId("queue-drag-badge")).toHaveText(QUEUE_REFUSAL_TEXTS.crossesCompact)
      await expect(behind.locator(".queue-grip")).toHaveCSS("cursor", "no-drop")
      await expect.poll(() => shownOnTop(compact.getByTestId("queue-row-text"))).toBe(true)
      await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-queue-compact-barrier.png`), animations: "disabled" })
    })
    await behind.focus()
    await page.keyboard.press("d")
    await expect(queued).toHaveCount(1)
    expect(answered.filter((entry) => QUEUE_ORDER.includes(entry.method))).toEqual([])
    if (phone) await page.keyboard.press("Escape")
    expect(await stopRun(page, answered)).toBeGreaterThan(first)
    await expect(page.getByTestId("owner-queued-prompt")).toHaveCount(0)

    await input.fill(COMPACT_PROMPT)
    await input.press("Escape")
    await input.press("Enter")
    await expect(page.getByRole("status").filter({ hasText: COMPACTED })).toBeVisible()
    await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
    const rows = await textsInOrder(page.getByTestId("chat").locator('[data-testid="notice"], [data-testid="agent-message"]'))
    const stopped = rows.lastIndexOf(STOPPED)
    expect(stopped).toBeGreaterThanOrEqual(0)
    expect(rows.findIndex((text) => text.includes(UNSCRIPTED_REPLY))).toBeGreaterThan(stopped)
    await input.fill(AFTER_COMPACT_PROMPT)
    await input.press("Enter")
    await expect(page.getByText(AFTER_COMPACT_REPLY, { exact: true })).toBeVisible()
    await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
    await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-controls-compacted.png`), animations: "disabled" })
    expect(errors).toEqual([])
  } finally {
    await page.request.post(`${runtime.modelOrigin}/release`)
  }
})

test("a goal set from Controls shows in Controls and on the strip, and both survive a reload", async ({ page }, info) => {
  test.setTimeout(120_000)
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const answered = recordAnswers(page)
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const phone = info.project.name === "phone"
  const chip = page.getByTestId("goal-chip")
  const card = page.getByTestId("active-goal")
  const status = card.getByTestId("goal-status")
  try {
    await openSession(page, info, runtime, "goal")
    expect(answered.find((entry) => entry.method === "session/new")?.result?._meta?.caudra?.features).toContain(GOAL_STATE_FEATURE)
    await holdRun(page, CANCEL_PROMPT, 1)
    await expect(chip).toHaveCount(0)

    await chatAction(page, "open-controls", phone)
    await page.getByLabel(GOAL_CONDITION_LABEL).fill(GOAL_CONDITION)
    await page.getByLabel(GOAL_CONDITION_LABEL).press("Enter")
    await expect(card.getByTestId("goal-condition")).toHaveText(GOAL_CONDITION)
    await expect(status).toHaveText(GOAL_STATUS.waitingForTurn)
    await expect(page.getByLabel(GOAL_CONDITION_LABEL)).toHaveCount(0)
    await shoot(page, info, GOAL_SHOTS, "01-active-goal", page.getByTestId("controls-panel"))
    await clickOutside(page, page.getByTestId("controls-panel"))
    await expect(chip).toHaveAccessibleName(GOAL_SUMMARY)
    await expect(chip.getByText(GOAL_CONDITION, { exact: true })).toBeVisible({ visible: !phone })
    expect((await page.getByTestId("status-activity").boundingBox())!.width).toBeGreaterThanOrEqual(MIN_ACTIVITY_PX)
    await shoot(page, info, GOAL_SHOTS, "02-goal-chip", page.getByTestId("status-strip"))

    await page.reload()
    await expect(chip).toHaveAccessibleName(GOAL_SUMMARY)
    await chip.click()
    await expect(card.getByTestId("goal-condition")).toHaveText(GOAL_CONDITION)
    await expect(status).toHaveText(GOAL_STATUS.waitingForTurn)
    await card.getByRole("button", { name: GOAL_ACTIONS, exact: true }).click()
    await page.getByRole("menuitem", { name: CLEAR_GOAL_LABEL, exact: true }).click()
    await page.getByRole("alertdialog", { name: CLEAR_GOAL_TITLE, exact: true }).getByRole("button", { name: CLEAR_GOAL_LABEL, exact: true }).click()
    await expect(card).toHaveCount(0)
    await expect(page.getByTestId("controls-panel")).toBeVisible()
    await expect(page.getByLabel(GOAL_CONDITION_LABEL)).toBeVisible()
    await expect(chip).toHaveCount(0)
    expect(errors).toEqual([])
  } finally {
    await page.request.post(`${runtime.modelOrigin}/release`)
  }
})

/** Sends `text` from the message box while the session plans behind Build
 * work, once the server refused it for a choice and the page asks for one. */
async function refusedForChoice(page: Page, answered: Answered[], text: string) {
  const prompts = () => answered.filter((entry) => entry.method === SESSION_PROMPT)
  const before = prompts().length
  const input = page.getByTestId("prompt")
  await input.fill(text)
  await input.press("Enter")
  const dialog = page.getByRole("dialog", { name: PLAN_CHOICE_TEXTS.title, exact: true })
  await expect(dialog).toBeVisible()
  await expect.poll(() => prompts().length).toBe(before + 1)
  const refused = prompts()[before]
  expect(refused.error).toMatchObject({ code: PLAN_CHOICE_CODE, data: { kind: PLAN_CHOICE_KIND } })
  expect(refused.params._meta?.caudra?.planChoice).toBeUndefined()
  return { dialog, messageId: refused.params._meta?.caudra?.messageId }
}

/** The prompt the page sent again with `choice`, once the server answered it. */
async function resent(answered: Answered[], choice: string) {
  await expect.poll(() => answered.some((entry) => entry.params._meta?.caudra?.planChoice === choice)).toBe(true)
  return answered.find((entry) => entry.params._meta?.caudra?.planChoice === choice)!
}

test("a prompt that would plan behind Build work asks how it goes in, and keeps the draft until it is chosen", async ({ page }, info) => {
  test.setTimeout(120_000)
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const answered = recordAnswers(page)
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const phone = info.project.name === "phone"
  const chat = page.getByTestId("chat")
  try {
    await openSession(page, info, runtime, "plan-choice")
    const input = page.getByTestId("prompt")
    expect(answered.find((entry) => entry.method === "session/new")?.result?._meta?.caudra?.features).toContain(PLAN_CHOICE_FEATURE)

    await holdRun(page, CANCEL_PROMPT, 1)
    await switchMode(page, PLAN_MODE)
    const kept = await refusedForChoice(page, answered, PLAN_QUEUE_PROMPT)
    await expect(kept.dialog.getByRole("button")).toHaveText([PLAN_CHOICE_TEXTS.keepEditing, PLAN_CHOICE_TEXTS.queue, PLAN_CHOICE_TEXTS.stop])
    await expect(input).toHaveValue(PLAN_QUEUE_PROMPT)
    await shoot(page, info, PLAN_SHOTS, "01-plan-choice")
    await page.keyboard.press("Escape")
    await expect(kept.dialog).toHaveCount(0)
    await expect(input).toHaveValue(PLAN_QUEUE_PROMPT)
    await (info.project.use.hasTouch ? expect(input).not : expect(input)).toBeFocused()

    const reloaded = await refusedForChoice(page, answered, PLAN_QUEUE_PROMPT)
    await page.reload()
    await expect(input).toHaveValue(PLAN_QUEUE_PROMPT)
    await expect(reloaded.dialog).toHaveCount(0)
    await expect(page.getByTestId("send")).toBeEnabled()

    const queued = await refusedForChoice(page, answered, PLAN_QUEUE_PROMPT)
    await queued.dialog.getByRole("button", { name: PLAN_CHOICE_TEXTS.queue, exact: true }).click()
    await expect(queued.dialog).toHaveCount(0)
    await expect(input).toHaveValue("")
    const rows = await trayRows(page, phone)
    await expect(rows.filter({ has: page.getByTestId("queue-row-text").getByText(PLAN_QUEUE_PROMPT, { exact: true }) })).toHaveCount(1)
    await shoot(page, info, PLAN_SHOTS, "02-queued-in-plan")
    if (phone) await page.keyboard.press("Escape")
    await page.request.post(`${runtime.modelOrigin}/release`)
    await expect(page.getByText(PLAN_QUEUE_REPLY, { exact: true })).toBeVisible()
    await expect(chat).toHaveAttribute("data-busy", "false")
    const queuedPrompt = await resent(answered, "queue")
    expect(queuedPrompt.error).toBeUndefined()
    expect(queuedPrompt.params._meta?.caudra?.messageId).not.toBe(queued.messageId)

    await switchMode(page, BUILD_MODE)
    await holdRun(page, `${CANCEL_PROMPT} Once more.`, 2)
    await switchMode(page, PLAN_MODE)
    const stopped = await refusedForChoice(page, answered, PLAN_STOP_PROMPT)
    await stopped.dialog.getByRole("button", { name: PLAN_CHOICE_TEXTS.stop, exact: true }).click()
    await expect(page.getByText(PLAN_STOP_REPLY, { exact: true })).toBeVisible()
    await expect(chat).toHaveAttribute("data-busy", "false")
    const stopPrompt = await resent(answered, "stop")
    expect(stopPrompt.error).toBeUndefined()
    expect(stopPrompt.params._meta?.caudra?.messageId).not.toBe(stopped.messageId)
    expect(errors).toEqual([])
  } finally {
    await page.request.post(`${runtime.modelOrigin}/release`)
  }
})
