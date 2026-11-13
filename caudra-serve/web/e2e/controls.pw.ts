import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { loggedEffects } from "./actions"
import { AFTER_COMPACT_PROMPT, AFTER_COMPACT_REPLY, CANCEL_PROMPT, CANCEL_STATUS, UNSCRIPTED_REPLY } from "./model"
import { dragRow, shownOnTop, trayRows } from "./queue"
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
  LIVE_SWITCH_FEATURE,
  QUEUE_LANES_FEATURE,
  QUEUE_REFUSAL_TEXTS,
  RETRY_NOW_FEATURE,
  REVERT_FEATURE,
  SESSION_CANCEL,
  UNREVERT_FEATURE,
  WORKFLOW_FEATURE,
} from "../src/acp/controls"
import { MENU_LABELS, NEXT_LABEL } from "../src/composer/send-keys"
import { DENSITY_GROUP, DENSITY_LABELS, DENSITY_NOTES } from "../src/chat/density"

const NOT_OFFERED = [
  WORKFLOW_FEATURE,
  AUTOMATION_FEATURE,
]
const COMPACTED = "Context compacted"
const STOPPED = "Stopped."
const BEHIND_COMPACT = "Wait behind the compact."
const SHOTS = "p7-density"
const QUEUE_ORDER = ["_caudra/queue/place", "_caudra/queue/move"]
const exec = promisify(execFile)

interface Answered {
  method: string
  params: { _meta?: { caudra?: { runId?: number } } }
  result?: { _meta?: { caudra?: { features?: string[]; cancel?: { status: string; runId?: number } } } }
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
      if (request) answered.push({ method: request.method, params: request.params, result: frame.result })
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

test("a server session offers only its own controls, fences Stop to the seen run and compacts", async ({ page }, info) => {
  test.setTimeout(120_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const project = join(runtime.project, `controls-${info.project.name}`)
  await mkdir(project, { recursive: true })
  await writeFile(join(project, "fixture.txt"), "Fenced stop fixture.\n")
  await exec("git", ["init", "-b", "controls-test"], { cwd: project, env: runtime.env })
  const answered = recordAnswers(page)
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  try {
    const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
    await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
    await expect(page.getByTestId("new-session-flow")).toBeVisible()
    if (!await page.getByTestId("cwd").isVisible()) await page.getByText("Advanced directory", { exact: true }).click()
    await page.getByTestId("cwd").fill(project)
    await page.getByTestId("new-session").click()
    const input = page.getByTestId("prompt")
    await expect(input).toBeVisible()
    const phone = info.project.name === "phone"

    const features = answered.find((entry) => entry.method === "session/new")?.result?._meta?.caudra?.features ?? []
    expect(features).toEqual(
      expect.arrayContaining([CANCEL_FEATURE, COMPACT_FEATURE, QUEUE_LANES_FEATURE, AUTOPILOT_FEATURE, GOAL_FEATURE, LIVE_SWITCH_FEATURE, RETRY_NOW_FEATURE, REVERT_FEATURE, UNREVERT_FEATURE, BTW_TASKS_FEATURE, BTW_NEW_THREAD_FEATURE]),
    )
    expect(features.filter((feature) => NOT_OFFERED.includes(feature))).toEqual([])
    await page.getByTestId("open-controls").click()
    await expect(page.getByRole("button", { name: "Engage autopilot", exact: true })).toBeVisible()
    await expect(page.getByLabel("Goal condition")).toBeVisible()
    const density = page.getByRole("radiogroup", { name: DENSITY_GROUP })
    const timeline = page.getByTestId("timeline")
    await expect(density.getByRole("radio", { name: DENSITY_LABELS.auto })).toBeChecked()
    await density.getByRole("radio", { name: DENSITY_LABELS.compact }).click()
    await expect(timeline).toHaveAttribute("data-density", "compact")
    await expect(page.getByText(DENSITY_NOTES.compact, { exact: true })).toBeVisible()
    await shoot(page, info, SHOTS, "02-density", page.getByTestId("controls-panel"))
    await page.reload()
    await expect(timeline).toHaveAttribute("data-density", "compact")
    await page.getByTestId("open-controls").click()
    await density.getByRole("radio", { name: DENSITY_LABELS.auto }).click()
    await expect(timeline).toHaveAttribute("data-density", "auto")
    const closeControls = page.getByRole("button", { name: "Close session controls", exact: true })
    await closeControls.click()
    const controls = page.getByTestId("controls-panel")
    await expect(controls).toHaveCount(0)
    await page.getByTestId("open-controls").click()
    await page.getByTestId("controls-body").evaluate((body) => body.scrollTo(0, body.scrollHeight))
    await expect(closeControls).toBeInViewport()
    await page.getByTestId("session-cwd").click()
    await expect(controls).toHaveCount(0)

    await holdRun(page, CANCEL_PROMPT, 1)
    const first = await stopRun(page, answered)
    await (await lastTurnMenu(page)).click()
    await expect(page.getByRole("menuitem", { name: "Revert", exact: true })).toHaveCount(1)
    await page.keyboard.press("Escape")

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
