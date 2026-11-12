import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { loggedEffects } from "./actions"
import { AFTER_COMPACT_PROMPT, AFTER_COMPACT_REPLY, CANCEL_PROMPT, CANCEL_STATUS, UNSCRIPTED_REPLY } from "./model"
import { lastTurnMenu, textsInOrder } from "./timeline"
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
  RETRY_NOW_FEATURE,
  REVERT_FEATURE,
  SESSION_CANCEL,
  UNREVERT_FEATURE,
  WORKFLOW_FEATURE,
} from "../src/acp/controls"

const NOT_OFFERED = [
  WORKFLOW_FEATURE,
  AUTOMATION_FEATURE,
]
const COMPACTED = "Context compacted"
const STOPPED = "Stopped."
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

    const features = answered.find((entry) => entry.method === "session/new")?.result?._meta?.caudra?.features ?? []
    expect(features).toEqual(
      expect.arrayContaining([CANCEL_FEATURE, COMPACT_FEATURE, QUEUE_LANES_FEATURE, AUTOPILOT_FEATURE, GOAL_FEATURE, LIVE_SWITCH_FEATURE, RETRY_NOW_FEATURE, REVERT_FEATURE, UNREVERT_FEATURE, BTW_TASKS_FEATURE, BTW_NEW_THREAD_FEATURE]),
    )
    expect(features.filter((feature) => NOT_OFFERED.includes(feature))).toEqual([])
    await page.getByTestId("open-controls").click()
    await expect(page.getByRole("button", { name: "Engage autopilot", exact: true })).toBeVisible()
    await expect(page.getByLabel("Goal condition")).toBeVisible()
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
    await expect(page.getByRole("combobox", { name: "Follow-up action" }).locator("option")).toHaveText(["Queue", "Steer", "Interrupt"])
    await input.fill(COMPACT_PROMPT)
    await input.press("Escape")
    await input.press("Enter")
    await expect(input).toHaveValue("")
    await expect(page.getByTestId("owner-queued-prompt")).toHaveAttribute("data-lane", "compact")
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
