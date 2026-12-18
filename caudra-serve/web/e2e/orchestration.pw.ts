import { expect, test, type Locator } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile, rm, stat, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import {
  ORCHESTRATION_PROMPT,
  ORCHESTRATION_LABEL,
  ORCHESTRATION_GUIDE,
  ORCHESTRATION_GUIDED,
  ORCHESTRATION_GUIDE_WAIT,
  ORCHESTRATION_REPLACE,
  ORCHESTRATION_REPLACED,
  ORCHESTRATION_REPLACE_WAIT,
  ORCHESTRATION_FIRST,
  ORCHESTRATION_LATEST,
  ORCHESTRATION_PAGE_MESSAGES,
  ORCHESTRATION_WAIT,
  BATCH_CHILDREN_PROMPT,
  BATCH_CHILDREN_REPLY,
  BATCH_CHILD_A_LABEL,
  BATCH_CHILD_A_WAIT,
  BATCH_CHILD_B_DONE,
  BATCH_CHILD_B_LABEL,
  CHILDREN_PROMPT,
  CHILDREN_REPLY,
  CHILD_A_LABEL,
  CHILD_A_STARTED,
  CHILD_A_WAIT,
  CHILD_B_LABEL,
  CHILD_B_STARTED,
  CHILD_B_WAIT,
  CHILD_GUIDE,
  CHILD_GUIDED_REPLY,
  BACKGROUND_CHILD_LABEL,
  BACKGROUND_CHILD_WAIT,
  BACKGROUND_PROMPT,
  BACKGROUND_REPLY,
  TUI_CHILD_LABEL,
  TUI_CHILD_LATER,
  TUI_CHILD_OUTPUT,
  TUI_CHILD_PROMPT,
  TUI_CHILD_READY,
  TUI_CHILD_RELEASE,
  TUI_CHILD_REPLY,
  TUI_CHILD_RUNNING,
  TUI_CHILD_SEARCHES,
  TUI_PARENT_REPLY,
} from "./model"
import { CALL_STEP, cardMenuItems, chooseCardAction, closeConversation, delegationCard, openConversation, shoot, stopFromView } from "./timeline"
import { heldBy, startTui, watchLinkStatuses, type Tui } from "./tui"
import {
  BACK_TO_MAIN,
  BACKGROUND_CHILD,
  CANCEL_SUBAGENT,
  CHILD_STATES,
  CLOSE_CONVERSATION,
  DOCK_REASONS,
  GUIDANCE_QUEUED,
  IN_BACKGROUND,
  OPEN_CONVERSATION,
  PHASE_WORDS,
} from "../client/src/chat/children/words"
import { JUMP_TO_LATEST } from "../client/src/chat/follow"
import { SESSION_MENU } from "../src/lib/menu-labels"
import { BACK_TO_TASKS, BACKGROUND, BACKGROUND_FEATURE, GUIDANCE_SENT, GUIDE_FIELD, REPLACE, REPLACE_CURRENT } from "../client/src/orchestration/model"
import { startSession } from "./actions"

const TUI_TIMEOUT = 30_000
const TUI_CHILD_TEST_TIMEOUT = 180_000
const TUI_CHILD_SHOTS = "tui-child-shots"
const DECISIONS_ENDPOINT = "fixture"
const DECISIONS_OFF = "off"
const DECISIONS_ACTIVE = "active"
/** A TUI that opens in Build, so its child may run a command that waits, and screens a snippet's output and nothing else. */
const TUI_SETTINGS = 'default_mode = "build"\n[decisions.features]\ncontent_screening = "shadow"\nskill_suggestions = "off"\ncode_suggestions = "off"\nquestion_tool_nudge = "off"\n'
const SCREENED_CHIP = "1 decision: would flag"
const RUNNING_SHELL = '[data-testid="tool-card"][data-tool="shell"][data-status="running"]'
const OUTPUT_BOX = "output-box"

/** The endpoint `caudra decisions list` marks active, or off when none is. */
const activeDecisions = (list: string) =>
  list.split("\n").map((line) => line.trim().split(/\s+/)).find((cells) => cells.length > 1 && cells.at(-1) === DECISIONS_ACTIVE)?.[0] ?? DECISIONS_OFF

test("guide, replace and cancel a real subagent through the Tasks panel", async ({
  page,
  request
}, info) => {
  const errors: string[] = []
  const external: string[] = []
  const guidance: { text: string; interrupt: boolean }[] = []
  const saves: { taskId: string; invocationId: string; messages: number }[] = []
  const requests: { method: string; params: Record<string, unknown> }[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  page.on("console", (message) => {
    if (message.type() === "error" && message.text().includes("Content Security Policy"))
      errors.push(message.text())
  })
  page.on("request", (req) => {
    if (new URL(req.url()).origin !== process.env.E2E_ORIGIN) external.push(req.url())
  })
  page.on("websocket", (socket) => {
    socket.on("framereceived", ({ payload }) => {
      const frame = JSON.parse(payload.toString())
      if (frame.params?.event?.type === "task_guidance_queued") guidance.push(frame.params.event)
      if (frame.params?.event?.type === "task_transcript_saved") saves.push(frame.params.event)
    })
    socket.on("framesent", ({ payload }) => {
      const frame = JSON.parse(payload.toString())
      if (frame.method?.startsWith("_caudra/task/") || frame.method === "_caudra/subagent/cancel")
        requests.push(frame)
    })
  })
  try {
    const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
    const modelLog = join(process.env.E2E_ARTIFACTS!, "model.jsonl")
    const modelStart = (await readFile(modelLog, "utf8").catch(() => "")).length
    const modelReached = (text: string) =>
      expect
        .poll(async () =>
          (await readFile(modelLog, "utf8")).slice(modelStart).includes(JSON.stringify(text))
        )
        .toBe(true)
    const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], {
      env: runtime.env,
      cwd: runtime.project
    })
    await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
    await startSession(page, runtime.project)
    await page.getByTestId("prompt").fill(ORCHESTRATION_PROMPT)
    await page.getByTestId("send").click()
    await expect(
      page.getByText("The orchestration child is running.", { exact: true })
    ).toBeVisible()
    await modelReached(ORCHESTRATION_WAIT)
    await expect.poll(() => saves.some((save) => save.messages > ORCHESTRATION_PAGE_MESSAGES)).toBe(true)
    const desktop = info.project.name === "desktop"
    const timeline = page.getByTestId("parent-lane").getByTestId("timeline")
    await expect(timeline).toHaveAttribute("data-follow", "following")
    if (!desktop) await page.getByRole("button", { name: "Toggle Sidebar", exact: true }).click()
    const row = page.locator('[data-testid="session-row"][data-active="true"]')
    const item = row.locator("xpath=ancestor::li[1]")
    await expect(row.getByTestId("subagent-count")).toBeVisible()
    await expect(item.locator("ul")).toHaveCount(0)
    if (desktop) {
      await row.hover()
      const card = page.getByTestId("rail-card")
      await card.getByRole("button", { name: ORCHESTRATION_LABEL }).click()
      await expect(card).toBeHidden()
    } else {
      await item.getByRole("button", { name: /^Actions for / }).click()
      await page.getByRole("menuitem", { name: ORCHESTRATION_LABEL }).click()
      await expect(row).toBeHidden()
    }
    await expect(timeline).toHaveAttribute("data-follow", "released")
    const started = delegationCard(page, { label: ORCHESTRATION_LABEL })
    await expect(started).toBeInViewport()
    const conversation = page.locator(`[data-testid="child-view"][data-child="${await started.getAttribute("data-child")}"]`)
    await expect(conversation).toBeVisible()
    await closeConversation(conversation)
    await page.getByRole("button", { name: new RegExp(`^${JUMP_TO_LATEST}`) }).click()
    if (desktop) await page.getByRole("button", { name: "Open right panel" }).click()
    await page
      .getByRole("navigation", {
        name: info.project.name === "desktop" ? "Right panel" : "Workspace",
        exact: true
      })
      .getByRole("button", { name: "Tasks", exact: true })
      .click()
    const panel = page.getByTestId("orchestration-panel")
    const lineage = panel.getByRole("list", { name: "Task lineage" })
    const task = lineage.getByRole("button", { name: new RegExp(ORCHESTRATION_LABEL) })
    await expect(lineage.getByRole("listitem").filter({ has: page.getByRole("button", { name: new RegExp(ORCHESTRATION_LABEL) }) })).toContainText("running")
    await page.screenshot({
      path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-orchestration-list.png`),
      animations: "disabled"
    })
    await task.click()
    if (desktop) await expect(page).toHaveURL(/panel=tasks.*task=/)
    const selectedUrl = page.url()
    await expect(conversation).toBeVisible()
    const transcript = conversation.getByTestId("message-list")
    await expect(transcript.getByText(ORCHESTRATION_LATEST, { exact: true })).toBeInViewport()
    if (desktop) await expect(panel.getByTestId("task-detail")).toBeVisible()
    await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-orchestration-tail.png`), animations: "disabled" })
    if (desktop) {
      await panel.getByRole("button", { name: BACK_TO_TASKS, exact: true }).click()
      await expect(task).toBeFocused()
      await expect(panel.locator('[aria-current="true"]')).toContainText(ORCHESTRATION_LABEL)
      await expect(conversation).toBeVisible()
      await task.click()
      await expect(page).toHaveURL(selectedUrl)
    }
    const input = conversation.getByRole("textbox", { name: GUIDE_FIELD, exact: true })
    await input.fill(ORCHESTRATION_GUIDE)
    await page.screenshot({
      path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-orchestration-guide.png`),
      animations: "disabled"
    })
    await input.press("Enter")
    await expect(conversation.getByRole("status").filter({ hasText: GUIDANCE_SENT })).toBeVisible()
    expect(guidance).toEqual(
      expect.arrayContaining([
        expect.objectContaining({
          text: expect.stringContaining(ORCHESTRATION_GUIDE),
          interrupt: false
        })
      ])
    )
    await request.post(`${runtime.modelOrigin}/release`)
    await modelReached(ORCHESTRATION_GUIDE_WAIT)
    await expect(transcript.getByText(ORCHESTRATION_GUIDED, { exact: true })).toBeVisible()
    await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-orchestration-live.png`), animations: "disabled" })
    await input.fill(ORCHESTRATION_REPLACE)
    await conversation.getByTestId("guide-send-menu").click()
    await page.getByRole("menuitem").filter({ hasText: REPLACE }).click()
    await expect(conversation.getByRole("group", { name: "Confirm replacement" })).toContainText(
      "cannot undo work already done"
    )
    expect(requests.filter((frame) => frame.method === "_caudra/task/guide")).toHaveLength(1)
    await conversation.getByRole("button", { name: REPLACE_CURRENT, exact: true }).click()
    await expect(conversation.getByRole("status").filter({ hasText: "Replacement accepted." })).toBeVisible()
    await modelReached(ORCHESTRATION_REPLACE_WAIT)
    await stopFromView(conversation)
    await expect(conversation.getByTestId("child-state")).toHaveText(CHILD_STATES.stopped)
    await expect(input).toBeDisabled()
    await expect(conversation.getByTestId("child-composer-reason")).toHaveText(DOCK_REASONS.stopped)
    await expect(transcript.getByText(ORCHESTRATION_REPLACED, { exact: true })).toBeVisible()
    await page.screenshot({
      path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-orchestration-transcript.png`),
      animations: "disabled"
    })
    await page.reload()
    // An ended background child has no card after a reload. Its task link, kept in the address, opens its saved run once the Tasks panel lists it.
    if (desktop) await expect(page).toHaveURL(selectedUrl)
    else await page.getByRole("navigation", { name: "Workspace", exact: true }).getByRole("button", { name: "Tasks", exact: true }).click()
    const reloaded = page.getByTestId("child-view")
    const saved = reloaded.getByTestId("message-list")
    await expect(saved.getByText(ORCHESTRATION_REPLACED, { exact: true })).toBeVisible()
    await expect(reloaded.getByRole("textbox", { name: GUIDE_FIELD, exact: true })).toBeDisabled()
    await expect(reloaded.getByTestId("child-composer-reason")).toHaveText(DOCK_REASONS.stopped)
    const reads = () => requests.filter((frame) => frame.method === "_caudra/task/transcript")
    expect(reads().some((frame) => frame.params.from === "end" && frame.params.cursor === undefined)).toBe(true)
    await expect.poll(() => reads().some((frame) => frame.params.cursor === 0)).toBe(true)
    await expect(saved.getByText(ORCHESTRATION_REPLACED, { exact: true })).toBeInViewport()
    await expect(reloaded.getByTestId("timeline")).toHaveAttribute("data-follow", "following")
    await expect(reloaded.getByRole("button", { name: new RegExp(`^${JUMP_TO_LATEST}`) })).toHaveCount(0)
    await saved.dispatchEvent("wheel", { deltaY: -1 })
    await expect(async () => {
      await saved.evaluate((scroller) => scroller.scrollBy(0, -scroller.clientHeight))
      await expect(saved.getByText(ORCHESTRATION_FIRST, { exact: true })).toBeAttached({ timeout: 1_000 })
    }).toPass()
    await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-orchestration-earlier.png`), animations: "disabled" })
    await expect(saved.getByRole("button", { name: /Fork|Retry|Edit prompt/ })).toHaveCount(0)
    expect(guidance).toEqual(
      expect.arrayContaining([
        expect.objectContaining({
          text: expect.stringContaining(ORCHESTRATION_REPLACE),
          interrupt: true
        })
      ])
    )
    expect(requests.filter((frame) => frame.method === "_caudra/task/guide")).toHaveLength(2)
    expect(requests.some((frame) => frame.method === "_caudra/subagent/cancel")).toBe(true)
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true)
    expect(errors).toEqual([])
    expect(external).toEqual([])
  } finally {
    await writeFile(
      join(process.env.E2E_ARTIFACTS!, `${info.project.name}-orchestration-errors.json`),
      JSON.stringify({ errors, external, guidance, saves, requests })
    )
  }
})

/** Where the child-session shots go, beside the run's other artifacts. */
const CHILD_SHOTS = "p5-shots"
/** Wide enough that a child's conversation shows beside its parent's, and narrow enough that it does not. */
const SPLIT_VIEWPORT = { width: 2000, height: 1000 }
const IN_PLACE_VIEWPORT = { width: 1100, height: 900 }
/** Short enough that the parent's timeline scrolls, so returning to it can lose the reader's place. */
const SHORT_IN_PLACE_VIEWPORT = { width: 1100, height: 560 }
test("two children stream into their cards and conversations, take guidance and a stop, and survive a reload", async ({ page, request }, info) => {
  test.setTimeout(240_000)
  const phone = info.project.use.isMobile === true
  const errors: string[] = []
  const sent: { method: string; params: Record<string, unknown> }[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  page.on("websocket", (socket) => {
    socket.on("framesent", ({ payload }) => {
      const frame = JSON.parse(payload.toString())
      if (frame.method?.startsWith("_caudra/task/") || frame.method === "_caudra/subagent/cancel") sent.push(frame)
    })
  })
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const modelLog = join(process.env.E2E_ARTIFACTS!, "model.jsonl")
  const modelStart = (await readFile(modelLog, "utf8").catch(() => "")).length
  const modelReached = (text: string) =>
    expect.poll(async () => (await readFile(modelLog, "utf8").catch(() => "")).slice(modelStart).includes(JSON.stringify(text)), { timeout: 30_000 }).toBe(true)
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, runtime.project)
  await page.getByTestId("prompt").fill(CHILDREN_PROMPT)
  await page.getByTestId("send").click()
  const parentId = decodeURIComponent(new URL(page.url()).pathname.split("/").at(-1)!)
  const first = delegationCard(page, { label: CHILD_A_LABEL })
  const second = delegationCard(page, { label: CHILD_B_LABEL })
  await modelReached(CHILD_A_WAIT)
  await modelReached(CHILD_B_WAIT)
  for (const card of [first, second]) {
    await expect(card).toHaveAttribute("data-state", "working")
    await expect(card.locator(CALL_STEP)).toHaveCount(1)
    await expect(card.getByTestId("delegation-step").last()).toHaveAttribute("data-now", "true")
    await expect(card.getByTestId("clock")).toBeVisible()
    await expect(card).not.toHaveAttribute("data-nested")
    await expect(card).toHaveCSS("border-top-width", "1px")
  }
  await shoot(page, info, CHILD_SHOTS, "01-card-running", first)
  await shoot(page, info, CHILD_SHOTS, "05-two-children")

  if (!phone) await page.setViewportSize(SPLIT_VIEWPORT)
  let view = await openConversation(first)
  await expect(view).toHaveAttribute("data-mode", phone ? "sheet" : "split")
  await expect(view).toContainText(CHILD_A_STARTED)
  await expect(view).toContainText(CHILD_A_WAIT)
  await expect(view).not.toContainText(CHILD_B_STARTED)
  await shoot(page, info, CHILD_SHOTS, phone ? "08-phone-sheet" : "06-split")
  if (!phone) {
    const handle = page.getByRole("separator", { name: "Resize side conversation" })
    const position = (await handle.boundingBox())!
    const width = () => view.evaluate(element => element.clientWidth)
    const before = await width()
    const y = position.y + position.height / 2
    await page.mouse.move(position.x + position.width / 2, y)
    await page.mouse.down()
    await page.mouse.move(position.x - 100, y, { steps: 6 })
    await page.mouse.up()
    await expect.poll(width).toBeGreaterThan(before + 60)
    const resized = await width()
    await closeConversation(view)
    view = await openConversation(first)
    await expect.poll(width).toBeCloseTo(resized, -1)
    const sessionMenu = page.getByRole("button", { name: SESSION_MENU, exact: true }).filter({ visible: true })
    await expect(view.getByRole("button", { name: SESSION_MENU, exact: true })).toHaveCount(0)
    await expect(sessionMenu).toHaveCount(1)
    const pending = view.getByRole("textbox", { name: GUIDE_FIELD, exact: true })
    await pending.fill(CHILD_GUIDE)
    await page.setViewportSize(IN_PLACE_VIEWPORT)
    await expect(view).toHaveAttribute("data-mode", "inplace")
    await expect(pending).toHaveValue(CHILD_GUIDE)
    await expect(view.getByTestId("back-to-main")).toHaveText(BACK_TO_MAIN)
    await expect(sessionMenu).toHaveCount(1)
    await expect(view.getByRole("button", { name: SESSION_MENU, exact: true })).toBeInViewport({ ratio: 1 })
    await shoot(page, info, CHILD_SHOTS, "07-in-place")
  }
  await expect(view.getByTestId("back-to-main").or(view.getByRole("button", { name: CLOSE_CONVERSATION, exact: true }))).toBeFocused()
  await page.keyboard.press("Escape")
  await expect(view).toHaveCount(0)
  await expect(first.getByRole("button", { name: OPEN_CONVERSATION, exact: true })).toBeFocused()
  if (!phone) {
    await page.setViewportSize(SHORT_IN_PLACE_VIEWPORT)
    const list = page.getByTestId("message-list")
    await list.dispatchEvent("wheel", { deltaY: -1 })
    await first.evaluate((element) => element.scrollIntoView({ block: "end" }))
    const reading = await list.evaluate((element) => ({ top: element.scrollTop, belowEnd: element.scrollHeight - element.clientHeight - element.scrollTop }))
    expect(reading.top).toBeGreaterThan(0)
    expect(reading.belowEnd).toBeGreaterThan(0)
    const covering = await openConversation(first)
    await expect(covering).toHaveAttribute("data-mode", "inplace")
    await closeConversation(covering)
    expect(await list.evaluate((element) => element.scrollTop)).toBe(reading.top)
    await page.setViewportSize(IN_PLACE_VIEWPORT)
  }

  await page.reload()
  await expect(first).toHaveAttribute("data-state", "working")
  await expect(second).toHaveAttribute("data-state", "working")
  view = await openConversation(first)
  await expect(view).toContainText(CHILD_A_STARTED)
  expect(sent.some((frame) => frame.method === "_caudra/task/transcript" && frame.params.sessionId === parentId)).toBe(true)
  await shoot(page, info, CHILD_SHOTS, "11-reloaded-mid-run")

  await closeConversation(view)
  view = await openConversation(second)
  await stopFromView(view)
  await expect(view.getByTestId("child-state")).toHaveText(CHILD_STATES.stopped)
  expect(sent.find((frame) => frame.method === "_caudra/subagent/cancel")?.params.sessionId).toBe(parentId)
  await closeConversation(view)
  await expect(second).toHaveAttribute("data-state", "stopped")
  await shoot(page, info, CHILD_SHOTS, "04-stopped")
  view = await openConversation(first)
  const guide = view.getByRole("textbox", { name: GUIDE_FIELD, exact: true })
  await guide.fill(CHILD_GUIDE)
  await guide.press("Escape")
  await expect(view).toBeVisible()
  await expect(guide).toHaveValue(CHILD_GUIDE)
  await shoot(page, info, CHILD_SHOTS, "09-child-composer")
  await guide.press("Enter")
  await expect(view.getByRole("status").filter({ hasText: GUIDANCE_SENT })).toBeVisible()
  expect(sent.find((frame) => frame.method === "_caudra/task/guide")?.params.sessionId).toBe(parentId)
  await closeConversation(view)
  await expect(first).toHaveAttribute("data-standing", GUIDANCE_QUEUED)
  await expect(page.getByText(/^Guidance queued for /)).toHaveCount(0)
  await shoot(page, info, CHILD_SHOTS, "14-card-guidance-queued", first)
  await request.post(`${runtime.modelOrigin}/release`)
  await expect(first).toHaveAttribute("data-state", "completed")
  await expect(first.getByRole("tabpanel", { name: "Results" })).toContainText(CHILD_GUIDED_REPLY)
  view = await openConversation(first)
  await expect(view).toContainText(CHILD_GUIDED_REPLY)
  await expect(view.getByTestId("child-state")).toHaveText(CHILD_STATES.completed)
  await closeConversation(view)
  await expect(page.getByText(CHILDREN_REPLY, { exact: true })).toBeVisible()
  await shoot(page, info, CHILD_SHOTS, "02-finished")
  await expect(first.getByTestId("delegation-ending")).toContainText(CHILD_GUIDED_REPLY)
  await shoot(page, info, CHILD_SHOTS, "16-card-result-open", first)
  await first.getByRole("tab", { name: "Activity" }).click()
  await expect(first.locator('[data-phase="guidance"]')).toContainText(CHILD_GUIDE)
  await expect(first.locator(CALL_STEP).first()).toBeVisible()
  expect(await first.locator(CALL_STEP).locator(".tool-target").allInnerTexts()).not.toContain("")
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true)
  expect(errors).toEqual([])
})

/** Where the background shots go, beside the run's other artifacts. */
const BACKGROUND_SHOTS = "stage2-background"
const SHOW_IN_CHAT_SHOTS = "show-in-chat"
const TASK_BACKGROUND = "_caudra/task/background"
test("a running child moves to the background from its card, and its card and the Tasks panel agree after a reload", async ({ page, request }, info) => {
  test.setTimeout(120_000)
  const phone = info.project.use.isMobile === true
  const errors: string[] = []
  const sent: { id: number; method: string; params: Record<string, unknown> }[] = []
  const answers = new Map<number, unknown>()
  let features: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  page.on("websocket", (socket) => {
    socket.on("framesent", ({ payload }) => {
      const frame = JSON.parse(payload.toString())
      if (frame.method === TASK_BACKGROUND) sent.push(frame)
    })
    socket.on("framereceived", ({ payload }) => {
      const frame = JSON.parse(payload.toString())
      if (frame.result?._meta?.caudra?.features && frame.result.sessionId) features = frame.result._meta.caudra.features
      if (frame.id !== undefined) answers.set(frame.id, frame.result ?? frame.error)
    })
  })
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const modelLog = join(process.env.E2E_ARTIFACTS!, "model.jsonl")
  const modelStart = (await readFile(modelLog, "utf8").catch(() => "")).length
  try {
    const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
    await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
    await startSession(page, runtime.project)
    await page.getByTestId("prompt").fill(BACKGROUND_PROMPT)
    await page.getByTestId("send").click()
    const parentId = decodeURIComponent(new URL(page.url()).pathname.split("/").at(-1)!)
    const card = delegationCard(page, { label: BACKGROUND_CHILD_LABEL })
    /** The card, its head, and the status strip say the same once the parent's turn went on without the child. */
    const agreesInBackground = async () => {
      await expect(card).toHaveAttribute("data-standing", IN_BACKGROUND)
      await expect(card.getByTestId("delegation-status")).toHaveText(IN_BACKGROUND)
      await expect(page.getByTestId("status-activity")).toHaveAttribute("data-activity", "ready")
    }
    await expect.poll(async () => (await readFile(modelLog, "utf8").catch(() => "")).slice(modelStart).includes(JSON.stringify(BACKGROUND_CHILD_WAIT)), { timeout: 30_000 }).toBe(true)
    expect(features).toContain(BACKGROUND_FEATURE)
    await expect(card).toHaveAttribute("data-state", "working")
    expect(await cardMenuItems(card)).toEqual([CANCEL_SUBAGENT, BACKGROUND_CHILD])
    await shoot(page, info, BACKGROUND_SHOTS, "01-card-offers-background", card)
    await chooseCardAction(card, BACKGROUND_CHILD)
    await expect(card).toHaveAttribute("data-standing", IN_BACKGROUND)
    await expect(page.getByText(BACKGROUND_REPLY, { exact: true })).toBeVisible()
    expect(await cardMenuItems(card)).toEqual([CANCEL_SUBAGENT])
    expect(sent).toHaveLength(1)
    expect(sent[0].params).toMatchObject({ sessionId: parentId, taskId: expect.any(String) })
    expect(answers.get(sent[0].id)).toMatchObject({ outcome: "backgrounded" })
    await agreesInBackground()
    await shoot(page, info, BACKGROUND_SHOTS, "02-card-in-background", card)

    if (!phone) await page.setViewportSize(SPLIT_VIEWPORT)
    const conversation = await openConversation(card)
    await page.emulateMedia({ reducedMotion: "reduce" })
    await conversation.getByTestId("child-show-in-chat").click()
    const delegation = page.getByTestId("parent-lane").locator(".timeline-row").filter({ has: card })
    await expect(delegation).toHaveAttribute("data-revealed", "true")
    await expect(card).toBeInViewport()
    expect(await delegation.evaluate((row) => row.contains(document.activeElement))).toBe(true)
    await expect(conversation).toHaveCount(phone ? 0 : 1)
    await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, SHOW_IN_CHAT_SHOTS, `${info.project.name}-delegation.png`) })
    await page.emulateMedia({ reducedMotion: "no-preference" })
    if (!phone) await closeConversation(conversation)

    await page.reload()
    await agreesInBackground()
    expect(await cardMenuItems(card)).not.toContain(BACKGROUND_CHILD)
    if (!phone) await page.getByRole("button", { name: "Open right panel" }).click()
    await page
      .getByRole("navigation", { name: phone ? "Workspace" : "Right panel", exact: true })
      .getByRole("button", { name: "Tasks", exact: true })
      .click()
    const lineage = page.getByTestId("orchestration-panel").getByRole("list", { name: "Task lineage" })
    const task = lineage.getByRole("listitem").filter({ has: page.getByRole("button", { name: new RegExp(BACKGROUND_CHILD_LABEL) }) })
    await expect(task).toContainText(BACKGROUND)
    await shoot(page, info, BACKGROUND_SHOTS, "03-tasks-in-background")
    if (phone) await page.getByRole("navigation", { name: "Workspace", exact: true }).getByRole("button", { name: "Tabs", exact: true }).click()

    await request.post(`${runtime.modelOrigin}/release`)
    await expect(card).toHaveAttribute("data-state", "completed")
    expect(sent).toHaveLength(1)
    expect(errors).toEqual([])
  } finally {
    await request.post(`${runtime.modelOrigin}/release`)
  }
})

const BATCH_SHOTS = "batch-children-shots"

test("children a batch started show inside the batch after its prompt, and its shell leaves no row", async ({ page, request }, info) => {
  test.setTimeout(180_000)
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const modelLog = join(process.env.E2E_ARTIFACTS!, "model.jsonl")
  const modelStart = (await readFile(modelLog, "utf8").catch(() => "")).length
  const modelReached = (text: string) =>
    expect.poll(async () => (await readFile(modelLog, "utf8").catch(() => "")).slice(modelStart).includes(JSON.stringify(text)), { timeout: 30_000 }).toBe(true)
  const batch = page.locator('[data-testid="tool-card"][data-tool="batch"]')
  const rowKeys = () => page.locator("[data-row-key]").evaluateAll((rows) => rows.map((row) => row.getAttribute("data-row-key")!))
  const inBatch = async () => {
    for (const label of [BATCH_CHILD_A_LABEL, BATCH_CHILD_B_LABEL]) {
      const child = batch.getByTestId("delegation-card").filter({ hasText: label })
      await expect(child).toHaveAttribute("data-nested", "true")
      await expect(child.getByRole("button", { name: OPEN_CONVERSATION, exact: true })).toHaveText(label)
      if (label === BATCH_CHILD_B_LABEL) await expect(child.getByRole("tabpanel", { name: "Results" })).toContainText(BATCH_CHILD_B_DONE)
    }
    await expect(page.locator('[data-row-key^="tool:"]')).toHaveCount(1)
    await expect(page.locator('[data-row-key^="subagent:"]')).toHaveCount(0)
    const keys = await rowKeys()
    const prompt = keys.findIndex((key) => key.startsWith("user:") || key.startsWith("prompt:"))
    expect(prompt).not.toBe(-1)
    expect(prompt).toBeLessThan(keys.findIndex((key) => key.startsWith("tool:")))
  }
  try {
    const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
    await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
    await startSession(page, runtime.project)
    await page.getByTestId("prompt").fill(BATCH_CHILDREN_PROMPT)
    await page.getByTestId("send").click()
    await modelReached(BATCH_CHILD_A_WAIT)
    await modelReached(BATCH_CHILD_B_DONE)
    await inBatch()
    await shoot(page, info, BATCH_SHOTS, "01-running", batch)

    await page.reload()
    await inBatch()
    await request.post(`${runtime.modelOrigin}/release`)
    await expect(page.getByText(BATCH_CHILDREN_REPLY, { exact: true })).toBeVisible()
    await inBatch()
    await shoot(page, info, BATCH_SHOTS, "02-settled", batch)
    expect(errors).toEqual([])
  } finally {
    await request.post(`${runtime.modelOrigin}/release`)
  }
})

test("a page joining a terminal's session sees its running child's batch, decision, command output, reply and phases, again after a reload", async ({ page, request }, info) => {
  test.skip(process.platform !== "linux", "The native PTY fixture requires Linux")
  test.setTimeout(TUI_CHILD_TEST_TIMEOUT)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const cli = (...args: string[]) => promisify(execFile)(runtime.binary, args, { cwd: runtime.project, env: runtime.env })
  const providers = join(runtime.env.XDG_CONFIG_HOME, runtime.env.CAUDRA_NAMESPACE, "providers.toml")
  const originalProviders = await readFile(providers)
  const originalDecisions = activeDecisions((await cli("decisions", "list")).stdout)
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  await watchLinkStatuses(page)
  const root = join(runtime.project, `child-tui-${info.project.name}`)
  const markers = [TUI_CHILD_READY, ...TUI_CHILD_LATER.map(({ marker }) => marker), TUI_CHILD_RELEASE].map((file) => join(root, file))
  const card = delegationCard(page, { label: TUI_CHILD_LABEL })
  /** Asserts that the command's `printed` lines so far show in its live tail, then has it print the next and sees that arrive without a reload. */
  const tailIsLive = async (view: Locator, printed: number) => {
    const tail = view.locator(RUNNING_SHELL).getByTestId(OUTPUT_BOX)
    for (const line of [TUI_CHILD_OUTPUT, ...TUI_CHILD_LATER.slice(0, printed).map(({ line }) => line)]) await expect(tail).toContainText(line)
    const next = TUI_CHILD_LATER[printed]
    await expect(tail).not.toContainText(next.line)
    await writeFile(join(root, next.marker), "")
    await expect(tail).toContainText(next.line)
  }
  const seesRunningChild = async (shot: string, printed?: number) => {
    const phase = printed === undefined ? "reply" : "command"
    await expect(card).toHaveAttribute("data-state", "working")
    await expect(page.getByTestId("subagent")).toHaveCount(0)
    const steps = card.locator(":scope .delegation-steps[data-depth='0'] > [data-testid='delegation-step']")
    await expect(steps.and(page.locator("[data-phase='thought']"))).toContainText(PHASE_WORDS.thought.done)
    const disclosure = steps.locator(":scope > button[aria-expanded]").first()
    await expect(disclosure).toHaveAttribute("aria-expanded", "false")
    const height = await card.evaluate(element => element.clientHeight)
    await disclosure.press("Enter")
    await expect(steps.locator(":scope > ol[data-calls] > [data-testid='delegation-step']")).toHaveCount(TUI_CHILD_SEARCHES)
    await disclosure.click()
    await expect.poll(() => card.evaluate(element => element.clientHeight)).toBe(height)
    const replies = steps.and(page.locator("[data-phase='reply']"))
    if (phase === "command") {
      await expect(replies).toHaveText([PHASE_WORDS.reply.done])
      await expect(steps.last()).toHaveAttribute("data-status", "running")
      await expect(steps.last()).not.toHaveAttribute("data-displaced")
    } else {
      await expect(replies).toHaveText([PHASE_WORDS.reply.done, PHASE_WORDS.reply.now])
      await expect(steps.last()).toHaveAttribute("data-now", "true")
    }
    if (printed === 0) {
      await shoot(page, info, TUI_CHILD_SHOTS, "00-activity", card)
      const activity = card.getByRole("tab", { name: "Activity" })
      const brief = card.getByRole("tab", { name: "Brief" })
      await activity.press("ArrowRight")
      await expect(brief).toBeFocused()
      await expect(card.getByRole("tabpanel", { name: "Brief" })).toBeVisible()
      await expect(steps).toHaveCount(0)
      await brief.press("Home")
      await expect(activity).toBeFocused()
      await expect(steps.last()).toBeVisible()
    }
    const view = await openConversation(card)
    const batch = view.locator('[data-testid="tool-card"][data-tool="batch"]')
    if ((await batch.getAttribute("data-open")) === "false") await batch.locator(".tool-toggle").first().click()
    await expect(batch.getByTestId("nested-call")).toHaveCount(TUI_CHILD_SEARCHES)
    await expect(view.locator('[data-testid="tool-card"][data-tool="code"] .tool-header').getByRole("button", { name: SCREENED_CHIP, exact: true })).toBeVisible()
    await expect(view.getByText(TUI_CHILD_RUNNING, { exact: true })).toBeVisible()
    if (printed === undefined) await expect(view.getByText(TUI_CHILD_REPLY, { exact: true })).toBeVisible()
    else await tailIsLive(view, printed)
    await shoot(page, info, TUI_CHILD_SHOTS, shot)
    await closeConversation(view)
  }
  let tui: Tui | undefined
  try {
    await writeFile(providers, `${originalProviders}\n[decisions.${DECISIONS_ENDPOINT}]\nprotocol = "openai"\nbase_url = "${runtime.modelOrigin}/v1"\n`)
    await cli("decisions", "use", DECISIONS_ENDPOINT)
    const { stdout } = await cli("serve")
    await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
    await expect(page.getByTestId("new-session-flow")).toBeVisible()
    await Promise.all(markers.map((marker) => rm(marker, { force: true })))
    tui = await startTui(runtime, root, join(process.env.E2E_ARTIFACTS!, `child-tui-config-${info.project.name}`), ["--yolo", "--prompt", TUI_CHILD_PROMPT], TUI_SETTINGS)
    const started = tui
    await expect.poll(started.stderr, { timeout: TUI_TIMEOUT }).toMatch(/PTY_PID=\d+/)
    const pid = Number(started.stderr().match(/PTY_PID=(\d+)/)![1])
    await expect.poll(() => heldBy(page, pid), { timeout: TUI_TIMEOUT }).toMatchObject({ holder: "terminal", held_by: { pid, kind: "tui" } })
    await expect.poll(() => stat(join(root, TUI_CHILD_READY)).then(() => true, () => false), { timeout: TUI_TIMEOUT }).toBe(true)
    await page.goto(`/sessions/${(await heldBy(page, pid))!.session}`)

    await seesRunningChild("01-command", 0)
    await page.reload()
    await seesRunningChild("02-command-reloaded", 1)

    await writeFile(join(root, TUI_CHILD_RELEASE), "")
    await seesRunningChild("03-reply")
    await page.reload()
    await seesRunningChild("04-reply-reloaded")

    await request.post(`${runtime.modelOrigin}/release`)
    await expect(card).toHaveAttribute("data-state", "completed")
    await expect(page.getByText(TUI_PARENT_REPLY, { exact: true })).toBeVisible()
    expect(errors).toEqual([])
  } finally {
    try {
      await request.post(`${runtime.modelOrigin}/release`)
    } finally {
      try {
        await Promise.all(markers.map((marker) => writeFile(marker, "").catch(() => undefined)))
        await tui?.stop()
      } finally {
        try {
          await writeFile(providers, originalProviders)
        } finally {
          try {
            await cli("decisions", "use", originalDecisions)
          } finally {
            if (tui) await info.attach("child-tui", { body: tui.screen() + "\n" + tui.stderr(), contentType: "text/plain" })
          }
        }
      }
    }
  }
})
