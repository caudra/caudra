import { test, expect, type Locator, type Page, type TestInfo } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFileSync } from "node:fs"
import { readFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { DRAFT_COMMAND, DRAFT_PROMPT, DRAFT_REPLY, DRAFT_SHOWN, HOLD_PROMPT, HOLD_STATUS, THINK_LINES, THINK_PROMPT, THINK_REPLY } from "./model"
import { backToLatest, revealEarlier, shoot } from "./timeline"
import { startSession } from "./actions"
import { AT_END_PX } from "../client/src/chat/follow"
import { MODELS_CHANGED } from "../client/src/acp/wire"
import { THINKING_LABEL, THOUGHT_LABEL } from "../client/src/chat/reasoning-summary"
import { CODE_FORMAT_KEY } from "../src/chat/code-format-setting"

const FIXTURES = new URL("../src/chat/fixtures/structured/", import.meta.url)
const SHELL_ID = "chat-tools-shell"
const DEFERRED_PREFIX = "chat-tools-deferred"
const LAID_OUT_PREFIX = "chat-tools-laid-out"
const CHAINED_COMMAND = "cd web && bun install --frozen-lockfile && bun run build"
const LAID_OUT_COMMAND = "cd web &&\n  bun install --frozen-lockfile &&\n  bun run build"
const WINDOW_LINES = 10
const MORE_LINES = 20
const SIDE_PARAGRAPHS = 30
const DEFERRED_LINES = 6000
const SLOP_PX = 1.5
const WHEEL_PX = 120
const SHOW_REASONING = "Show full reasoning"
const PAUSED = "Paused"
const OUTPUT_BOX = "output-box"
const PAUSED_PILL = "output-box-pill"
const LIVE_REASONING = "Live reasoning"
/** How long a thought took, once the server said it. */
const SETTLED_TIME = /^· \d+(\.\d)?s$/
const SHOW_RAW = "Show raw"
const LOAD_FULL = "Load full output"
const NOT_APPLIED = "Not applied"
const NESTING_SHOTS = "g2-nesting"
const MIN_TOUCH_PX = 44
/** The tallest a row under another row may be under a mouse. */
const MAX_NESTED_ROW_PX = 28
const NO_BORDER = ["0px", "0px", "0px", "0px"]
const STICKY_ID = "chat-tools-sticky"
const STICKY_SHOTS = "sticky-headers"
/** Enough reads that a batch of them runs taller than the view. */
const STICKY_READS = 40
/** How far apart two edges may land and still meet. */
const EDGE_PX = 1

const WRITE_ID = "chat-tools-write"
const WRITE_PATH = "drafted.ts"
/** More lines than the patch box shows at once. */
const WRITE_LINES = 40
const WRITE_CARD = JSON.parse(readFileSync(new URL("card-file_write.json", FIXTURES), "utf8")).card
const COPY_FIRST = "Read **carefully** first."
const COPY_SECOND = "Then run:\n\n```sh\nls -la\n```\n\nand then."
const COPY_TABLE = "| **Name** | Count |\n| --- | ---: |\n| Alpine | `42` |"

/** The command block of the call the scripted model streams. */
const DRAFTED_CODE = '[data-row-key*="tool:fixture-"] [data-testid="code-block"] code'

interface ToolsWindow extends Window {
  toolSocket: WebSocket
  deferredText: string
  draftedTexts: string[]
}

const fixture = (family: string) => JSON.parse(readFileSync(new URL(`body-${family}.json`, FIXTURES), "utf8"))
const lines = (from: number, to: number) => Array.from({ length: to - from }, (_, index) => `test case ${from + index} ... ok`).join("\n") + "\n"

/** Opens a new session in the test project. Requests for the output of a deferred call are answered
 * here, from `deferredText`, a page at a time. */
async function openSession(page: Page, origin = ""): Promise<{ modelOrigin: string }> {
  await page.addInitScript((prefix) => {
    const NativeSocket = WebSocket
    window.WebSocket = class extends NativeSocket {
      constructor(url: string | URL, protocols?: string | string[]) {
        super(url, protocols)
        if (String(url).includes("/api/acp?")) (window as unknown as ToolsWindow).toolSocket = this
      }
      send(data: Parameters<WebSocket["send"]>[0]) {
        const message = typeof data === "string" ? JSON.parse(data) : null
        if (message?.method !== "_caudra/tool/output" || !String(message.params.toolCallId).startsWith(prefix)) return super.send(data)
        const bytes = new TextEncoder().encode((window as unknown as ToolsWindow).deferredText)
        const { offset, limit, handle } = message.params
        const end = Math.min(bytes.length, offset + limit)
        const result = { handle, bytes: bytes.length, offset, nextOffset: end === bytes.length ? null : end, text: new TextDecoder().decode(bytes.slice(offset, end)) }
        setTimeout(() => this.dispatchEvent(new MessageEvent("message", { data: JSON.stringify({ jsonrpc: "2.0", id: message.id, result }) })))
      }
    }
  }, DEFERRED_PREFIX)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`${origin}/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, runtime.project)
  return runtime
}

/** Opens a session whose turn holds, so what the page is sent next lands in a running turn. */
async function start(page: Page) {
  await openSession(page)
  await page.getByTestId("prompt").fill(HOLD_PROMPT)
  await page.getByTestId("send").click()
  await expect(page.getByText(HOLD_STATUS, { exact: true })).toBeVisible({ timeout: 15000 })
}

/** Hands the page a notification as if the server had sent it. */
async function heard(page: Page, method: string, params: Record<string, unknown>) {
  await page.evaluate(({ method, params }) => {
    const sessionId = decodeURIComponent(location.pathname.split("/").at(-1)!)
    ;(window as unknown as ToolsWindow).toolSocket.dispatchEvent(new MessageEvent("message", { data: JSON.stringify({ jsonrpc: "2.0", method, params: { sessionId, ...params } }) }))
  }, { method, params })
}

const update = (page: Page, update: Record<string, unknown>) => heard(page, "session/update", { update })
const reply = (page: Page, messageId: string, text: string) => update(page, { sessionUpdate: "agent_message_chunk", messageId, content: { type: "text", text } })
const printed = (page: Page, toolCallId: string, tail: string) => heard(page, "_caudra/event", { runId: null, event: { type: "shellOutput", toolCallId, tail, bytes: tail.length } })

function call(page: Page, toolCallId: string, status: string, meta: Record<string, unknown>, extra: Record<string, unknown> = {}) {
  return update(page, { sessionUpdate: "tool_call", toolCallId, title: toolCallId, status, _meta: { caudra: meta }, ...extra })
}

function settle(page: Page, toolCallId: string, meta: Record<string, unknown>) {
  return update(page, { sessionUpdate: "tool_call_update", toolCallId, status: "completed", _meta: { caudra: meta } })
}

async function paint(page: Page) {
  await page.evaluate(() => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))))
}

const paragraphs = (label: string) => Array.from({ length: SIDE_PARAGRAPHS }, (_, index) => `${label} paragraph ${index}.\n\n`).join("")
const toolRow = (page: Page, id: string) => page.locator(`[data-row-key="work:tool:${id}"], [data-row-key="tool:${id}"]`)
const top = async (row: Locator) => (await row.boundingBox())!.y

/** A shell call that has printed `count` lines under a reply long enough that the timeline
 * scrolls, and above `below`, if anything. */
async function runningShell(page: Page, count: number, below: string | null = paragraphs("Later")) {
  const shell = fixture("shell")
  await reply(page, "tools-above", paragraphs("Earlier"))
  await call(page, SHELL_ID, "in_progress", { toolName: "shell", card: shell.card }, { rawInput: { command: "cargo test" } })
  if (below !== null) await reply(page, "tools-below", below)
  await printed(page, SHELL_ID, lines(0, count))
  const box = toolRow(page, SHELL_ID).getByTestId(OUTPUT_BOX)
  await expect(box).toContainText(`test case ${count - 1} ... ok`)
  return box
}

/** Takes the timeline past `row` with a long reply, so its ended box lets go, then brings `row` back into view. */
async function passAndReturn(page: Page, row: Locator) {
  await reply(page, "tools-past", paragraphs("Past"))
  await expect(row.getByTestId(OUTPUT_BOX)).toHaveCount(0)
  await revealEarlier(page, row)
  await paint(page)
}

/** Lets go of the timeline's end and brings `row` into view, as a reader scrolling back would. */
async function readAt(page: Page, row: Locator) {
  await page.getByTestId("message-list").dispatchEvent("wheel", { deltaY: -1 })
  await expect(page.getByTestId("timeline")).toHaveAttribute("data-follow", "released")
  await row.evaluate((element) => element.scrollIntoView({ block: "center" }))
  await paint(page)
}

test("a running shell keeps its place and height while it prints and when it settles", async ({ page }) => {
  await start(page)
  await runningShell(page, WINDOW_LINES + 2)
  const shell = toolRow(page, SHELL_ID)
  const below = page.locator('[data-row-key="agent:tools-below"]')
  await readAt(page, shell)
  const shellTop = await top(shell)
  const belowTop = await top(below)

  for (let line = WINDOW_LINES + 2; line < WINDOW_LINES + MORE_LINES; line++) {
    await printed(page, SHELL_ID, lines(0, line + 1))
    await paint(page)
    expect(Math.abs((await top(shell)) - shellTop)).toBeLessThan(SLOP_PX)
    expect(Math.abs((await top(below)) - belowTop)).toBeLessThan(SLOP_PX)
  }
  await printed(page, SHELL_ID, lines(0, 1))
  await paint(page)
  expect(Math.abs((await top(below)) - belowTop)).toBeLessThan(SLOP_PX)

  await settle(page, SHELL_ID, { output: fixture("shell").output })
  await expect(shell.getByTestId("tool-card")).toHaveAttribute("data-status", "succeeded")
  await expect(shell.getByTestId(OUTPUT_BOX)).toHaveAttribute("data-running", "false")
  await paint(page)
  expect(Math.abs((await top(shell)) - shellTop)).toBeLessThan(SLOP_PX)
  expect(Math.abs((await top(below)) - belowTop)).toBeLessThan(SLOP_PX)
  await page.getByTestId("stop").click()
})

test("a shell command grows as the model writes it and never loses what it showed", async ({ page }) => {
  const runtime = await openSession(page)
  await page.evaluate((selector) => {
    const seen: string[] = []
    ;(window as unknown as ToolsWindow).draftedTexts = seen
    new MutationObserver(() => {
      const text = document.querySelector(selector)?.textContent
      if (text && text !== seen.at(-1)) seen.push(text)
    }).observe(document.body, { subtree: true, childList: true, characterData: true })
  }, DRAFTED_CODE)
  await page.getByTestId("prompt").fill(DRAFT_PROMPT)
  await page.getByTestId("send").click()
  const command = page.locator(DRAFTED_CODE).first()

  for (const [at, shown] of DRAFT_SHOWN.entries()) {
    if (at > 0) await page.request.post(`${runtime.modelOrigin}/release`)
    await expect(command).toHaveText(shown, { timeout: 15000 })
  }
  await expect(page.getByText(DRAFT_REPLY, { exact: true })).toBeVisible({ timeout: 15000 })

  const seen = await page.evaluate(() => (window as unknown as ToolsWindow).draftedTexts)
  expect(seen.at(-1)).toBe(DRAFT_COMMAND)
  for (const [at, text] of seen.slice(1).entries()) expect(text.startsWith(seen[at]!)).toBe(true)
})

test("a shell command shows laid out until the reader turns that off, for every command after it", async ({ page }) => {
  await start(page)
  const { card, output } = fixture("shell")
  const commandOf = async (id: string) => {
    await call(page, id, "completed", { toolName: "shell", card, output }, { rawInput: { command: CHAINED_COMMAND } })
    const tool = page.getByTestId("tool-card").filter({ has: page.locator(".tool-target", { hasText: id }) })
    const toggle = tool.locator(".tool-toggle")
    if ((await toggle.getAttribute("aria-expanded")) === "false") await toggle.click()
    return tool.getByTestId("code-block").first()
  }

  const first = await commandOf(`${LAID_OUT_PREFIX}-1`)
  await expect(first.locator("code")).toHaveText(LAID_OUT_COMMAND, { useInnerText: true })
  await first.getByTestId("code-block-format").click()
  await expect(first.locator("code")).toHaveText(CHAINED_COMMAND, { useInnerText: true })
  expect(await page.evaluate((key) => localStorage.getItem(key), CODE_FORMAT_KEY)).toBe("off")

  const second = await commandOf(`${LAID_OUT_PREFIX}-2`)
  await expect(second.locator("code")).toHaveText(CHAINED_COMMAND, { useInnerText: true })
  await expect(second.getByTestId("code-block-format")).toHaveAttribute("aria-pressed", "false")
  await page.getByTestId("stop").click()
})

test("a shell that ends a followed timeline keeps its place and height when it settles shorter, and folds once passed", async ({ page }) => {
  await start(page)
  await runningShell(page, WINDOW_LINES + 2, null)
  await expect(page.getByTestId("timeline")).toHaveAttribute("data-follow", "following")
  const shell = toolRow(page, SHELL_ID)
  const content = shell.locator(".tool-body > *")
  const contentHeight = () => content.evaluateAll((nodes) => nodes.reduce((sum, node) => sum + node.getBoundingClientRect().height, 0))
  await paint(page)
  const shellTop = await top(shell)
  const runningHeight = await contentHeight()
  const { Shell } = fixture("shell").output

  await settle(page, SHELL_ID, { output: { Shell: { ...Shell, filter: null, stdout: lines(0, 1), stderr: "" } } })
  await expect(shell.getByTestId("tool-card")).toHaveAttribute("data-status", "succeeded")
  await paint(page)

  expect(Math.abs((await contentHeight()) - runningHeight)).toBeLessThan(SLOP_PX)
  expect(Math.abs((await top(shell)) - shellTop)).toBeLessThan(SLOP_PX)
  await passAndReturn(page, shell)
  expect(await contentHeight()).toBeLessThan(runningHeight)
  await page.getByTestId("stop").click()
})

test("the wheel over a window scrolls the timeline until the reader clicks inside, and the window follows again back at its end", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "a wheel is a desktop pointer")
  await start(page)
  const window = await runningShell(page, WINDOW_LINES + MORE_LINES)
  const scroller = window.getByRole("group", { name: "Live output", exact: true })
  const list = page.getByTestId("message-list")
  await readAt(page, toolRow(page, SHELL_ID))
  const box = (await scroller.boundingBox())!
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2)
  const scrolled = () => list.evaluate((node) => node.scrollTop)
  const inside = () => scroller.evaluate((node) => node.scrollTop)
  const listBefore = await scrolled()
  const windowBefore = await inside()

  await page.mouse.wheel(0, -WHEEL_PX)
  await expect.poll(scrolled).toBeLessThan(listBefore)
  expect(await inside()).toBe(windowBefore)
  await expect(window.getByTestId(PAUSED_PILL)).toHaveCount(0)

  const moved = (await scroller.boundingBox())!
  await page.mouse.click(moved.x + moved.width / 2, moved.y + moved.height / 2)
  await expect(scroller).toHaveAttribute("data-captured", "true")
  const listHeld = await scrolled()
  await page.mouse.wheel(0, -WHEEL_PX)
  await expect.poll(inside).toBeLessThan(windowBefore)
  expect(await scrolled()).toBe(listHeld)
  await expect(window).toContainText(PAUSED)

  const newest = `test case ${WINDOW_LINES + MORE_LINES} ... ok`
  await printed(page, SHELL_ID, lines(0, WINDOW_LINES + MORE_LINES + 1))
  await expect(scroller).not.toContainText(newest)
  await page.mouse.wheel(0, WHEEL_PX * MORE_LINES)
  await expect(window.getByTestId(PAUSED_PILL)).toHaveCount(0)
  await expect(scroller).toContainText(newest)
  expect(await scrolled()).toBe(listHeld)
  await page.getByTestId("stop").click()
})

test("the model picker keeps the current provider above its models", async ({ page }) => {
  await openSession(page)
  await page.getByTestId("picker-model").click()
  const picker = page.getByRole("dialog", { name: "Choose a model" })
  await expect(picker.getByRole("list", { name: "Models", exact: true })).toBeVisible()
  const providers = ["North", "South"]
  const models = providers.flatMap((provider) => Array.from({ length: 30 }, (_, index) => ({
    id: `${provider}/${index}`, name: `Model ${index}`, provider, contextWindow: 8192, fast: false, efforts: []
  })))
  await heard(page, MODELS_CHANGED, { defaultModel: models[0].id, models })
  for (const name of providers) {
    const group = picker.getByRole("list", { name, exact: true })
    await group.getByText("Model 15", { exact: true }).scrollIntoViewIfNeeded()
    const heading = picker.getByRole("heading", { name, exact: true })
    await expect.poll(() => heading.evaluate((node) => {
      const top = node.closest('[data-slot="dialog-body"]')!.getBoundingClientRect().top
      return Math.abs(node.parentElement!.getBoundingClientRect().top - top)
    })).toBeLessThan(2)
  }
  await picker.getByRole("textbox").fill(providers[0])
  await expect(picker.getByRole("heading", { name: providers[1] })).toHaveCount(0)
  await expect(picker.getByText("Model 0", { exact: true })).toBeInViewport()
})

test("a thought says it is thinking, with its clock, until it ends, and its open window keeps to its end", async ({ page }, info) => {
  const runtime = await openSession(page)
  await page.getByTestId("prompt").fill(THINK_PROMPT)
  await page.getByTestId("send").click()
  const thought = page.getByTestId("thought")
  const title = thought.locator(".thought-title")
  await expect(title).toHaveText(THINKING_LABEL, { timeout: 15000 })
  await expect(thought.locator(".thought-time").getByTestId("clock")).toBeVisible()

  await expect(thought.locator("button.thought-line")).toHaveAttribute("aria-expanded", "true")
  const reasoning = thought.getByRole("group", { name: LIVE_REASONING, exact: true })
  await expect(reasoning).toContainText(`Step ${THINK_LINES} of`)
  const fromEnd = () => reasoning.evaluate((node) => node.scrollHeight - node.scrollTop - node.clientHeight)
  await expect.poll(fromEnd).toBeLessThanOrEqual(AT_END_PX)
  await expect(thought).not.toContainText("Following")
  if (info.project.name === "desktop") {
    const box = (await reasoning.boundingBox())!
    await page.mouse.click(box.x + box.width / 2, box.y + box.height / 2)
    await page.mouse.wheel(0, -WHEEL_PX)
    await expect(thought).toContainText(PAUSED)
    await page.mouse.wheel(0, WHEEL_PX * MORE_LINES)
    await expect(thought).not.toContainText(PAUSED)
    await expect.poll(fromEnd).toBeLessThanOrEqual(AT_END_PX)
  }

  await page.request.post(`${runtime.modelOrigin}/release`)
  await expect(page.getByText(THINK_REPLY, { exact: true })).toBeVisible({ timeout: 15000 })
  await expect(title).toHaveText(THOUGHT_LABEL)
  await expect(thought.locator(".thought-time")).toHaveText(SETTLED_TIME)
  await expect(thought.getByTestId("clock")).toHaveCount(0)
  const first = thought.getByText("Step 1 of weighing the fixture.", { exact: true })
  const last = thought.getByText(`Step ${THINK_LINES} of weighing the fixture.`, { exact: true })
  await expect(first).not.toBeInViewport()
  await expect(last).toBeInViewport()
  await thought.getByRole("button", { name: SHOW_REASONING }).click()
  await expect(first).toBeInViewport()
  await thought.getByRole("button", { name: "Show less" }).click()
  await expect(first).not.toBeInViewport()
  await expect(last).toBeInViewport()
  await title.click()
  await expect(last).toHaveCount(0)
})

/** Each kind of body, drawn from its fixture, saved in both themes for a person to look at. */
test("tool bodies draw their outputs", async ({ page }, info) => {
  await start(page)
  const shots: string[] = []
  const shoot = async (name: string) => {
    for (const scheme of ["light", "dark"] as const) {
      await page.emulateMedia({ colorScheme: scheme })
      await paint(page)
      await page.getByTestId("timeline").screenshot({ path: shotPath(info, scheme, name), animations: "disabled" })
    }
    shots.push(name)
  }
  const opened = async (id: string) => {
    const row = toolRow(page, id)
    const toggle = row.locator(".tool-toggle").first()
    if ((await toggle.getAttribute("aria-expanded")) === "false") await toggle.click()
    return row
  }

  const window = await runningShell(page, WINDOW_LINES + 5, "Below the running shell.")
  await expect(window).toHaveAttribute("data-running", "true")
  await shoot("shell-running")
  await settle(page, SHELL_ID, { output: fixture("shell").output })
  const shell = toolRow(page, SHELL_ID)
  await expect(window).toHaveAttribute("data-running", "false")
  await expect(window).toContainText("Exit 101")
  await shoot("shell-settled")
  await passAndReturn(page, shell)
  await shell.getByRole("button", { name: SHOW_RAW, exact: true }).click()
  await expect(shell.getByRole("region", { name: "stderr", exact: true })).toContainText("error: test failed")
  await expect(shell).toContainText("Exit 101")
  await shoot("shell-folded")
  await backToLatest(page)

  const edit = fixture("edit")
  await call(page, "chat-tools-edit", "pending", { toolName: "file_edit", card: edit.card, preview: edit.preview, stage: "drafting" })
  const editRow = toolRow(page, "chat-tools-edit")
  await expect(editRow.locator('.tool-change[data-state="proposed"]')).toBeVisible()
  await shoot("edit-proposed")
  await settle(page, "chat-tools-edit", { output: edit.output })
  await expect(editRow.locator('.tool-change[data-state="applied"]')).toBeVisible()
  await shoot("edit-applied")
  await call(page, "chat-tools-edit-failed", "pending", { toolName: "file_edit", card: edit.card, preview: edit.preview, stage: "drafting" })
  await update(page, { sessionUpdate: "tool_call_update", toolCallId: "chat-tools-edit-failed", status: "failed", _meta: { caudra: { outcome: "denied" } } })
  await expect(toolRow(page, "chat-tools-edit-failed").locator('.tool-change[data-state="proposed"]')).toContainText(NOT_APPLIED)
  await shoot("edit-not-applied")

  const search = fixture("search")
  await call(page, "chat-tools-search", "completed", search, { rawInput: { pattern: "(?i)follow" } })
  const searchRow = await opened("chat-tools-search")
  await expect(searchRow.locator("mark").first()).toBeVisible()
  await shoot("search")

  await call(page, "chat-tools-batch", "completed", fixture("batch"))
  const batch = await opened("chat-tools-batch")
  await expect(batch.getByTestId("nested-call").filter({ hasText: "2 reads" }).locator(".tool-toggle").first()).toHaveAttribute("aria-expanded", "true")
  await expect(batch.getByTestId("nested-call")).toHaveCount(5)
  await shoot("batch")

  const code = fixture("code")
  await call(page, "chat-tools-code", "in_progress", { toolName: "code", card: code.card })
  await settle(page, "chat-tools-code", { output: code.output })
  const codeRow = await opened("chat-tools-code")
  const returned = codeRow.getByTestId("json-tree")
  await expect(returned).toHaveCount(0)
  await codeRow.getByRole("button", { name: /Returned.*3 keys/ }).click()
  await expect(returned.getByRole("tree")).toBeVisible()
  await expect(returned.getByRole("group", { name: "JSON controls" })).toHaveCount(0)
  await codeRow.getByRole("button", { name: "Tools", exact: true }).click()
  await returned.getByRole("button", { name: "Collapse all" }).click()
  const root = returned.getByRole("treeitem").first()
  await expect(root).toContainText("{…} 3 keys")
  await root.press("ArrowRight")
  await expect(returned.getByRole("treeitem", { name: /"title":/ })).toContainText("Wheel capture in tool windows")
  await shoot("code")

  await call(page, "chat-tools-mcp", "completed", fixture("mcp"))
  const mcp = await opened("chat-tools-mcp")
  await expect(mcp.getByRole("treeitem", { name: /"state":/ })).toContainText('"open"')
  await shoot("mcp")

  const deferredText = JSON.stringify({ Shell: { ...fixture("shell").output.Shell, filter: null, stdout: lines(0, DEFERRED_LINES), model_text: lines(0, DEFERRED_LINES) } })
  await page.evaluate((text) => void ((window as unknown as ToolsWindow).deferredText = text), deferredText)
  await call(page, `${DEFERRED_PREFIX}-1`, "completed", { toolName: "shell", card: fixture("shell").card, output: { deferred: true, bytes: Buffer.byteLength(deferredText), handle: "large" } })
  const deferred = await opened(`${DEFERRED_PREFIX}-1`)
  await expect(deferred.getByTestId("deferred-preview")).toContainText("test case 0 ... ok")
  await shoot("deferred")
  await deferred.getByRole("button", { name: LOAD_FULL, exact: true }).click()
  await expect(deferred.locator('[data-card-kind="Shell"]')).toContainText("Exit 101")

  expect(shots).toHaveLength(11)
  await page.getByTestId("stop").click()
})

test("a JSON tree copies its value on plain HTTP", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "The clipboard is the same on every viewport.")
  const { insecureOrigin } = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  test.skip(!insecureOrigin, "This machine has no LAN address.")
  await openSession(page, insecureOrigin)
  expect(await page.evaluate(() => [isSecureContext, typeof navigator.clipboard])).toEqual([false, "undefined"])
  const id = "chat-tools-copy-json"
  await call(page, id, "completed", fixture("mcp"))
  const row = toolRow(page, id)
  const toggle = row.locator(".tool-toggle").first()
  if (await toggle.getAttribute("aria-expanded") === "false") await toggle.click()
  await row.getByTestId("json-tree").getByRole("button", { name: "Copy", exact: true }).click()
  await expect(page.locator("[data-sonner-toast]").filter({ hasText: "Value copied" })).toBeVisible()
  await page.setContent("<textarea></textarea>")
  const pasted = page.getByRole("textbox")
  await pasted.press("ControlOrMeta+V")
  await expect(pasted).toHaveValue(JSON.stringify(fixture("mcp").output.Mcp.structured, null, 2))
})

/** Rows under other rows draw no box, open from the keyboard, and stay a finger's size under a finger. */
test("calls inside calls are rows on a rail, never boxes", async ({ page }, info) => {
  await start(page)
  const touch = info.project.use.hasTouch === true
  const borders = (element: Locator) => element.evaluate((node) => {
    const style = getComputedStyle(node)
    return [style.borderTopWidth, style.borderRightWidth, style.borderBottomWidth, style.borderLeftWidth]
  })

  const read = fixture("read")
  await call(page, "chat-tools-alone", "failed", { toolName: "file_read", card: read.card })
  await reply(page, "between-runs", "Then two reads at once.")
  await call(page, "chat-tools-first", "failed", { toolName: "file_read", card: read.card })
  await call(page, "chat-tools-second", "failed", { toolName: "file_read", card: read.card })
  const alone = toolRow(page, "chat-tools-alone").getByTestId("tool-card")
  await expect(alone).toHaveAttribute("data-frame", "card")
  expect(await borders(alone)).not.toEqual(NO_BORDER)
  const grouped = page.locator('[data-row-key="work:tool:chat-tools-first"]').getByTestId("tool-card")
  await expect(grouped).toHaveCount(2)
  for (const row of await grouped.all()) {
    await expect(row).toHaveAttribute("data-frame", "row")
    await expect(row).toHaveAttribute("data-nested", "true")
    await expect(row).toHaveAttribute("data-open", "true")
    expect(await borders(row)).toEqual(NO_BORDER)
  }
  await shoot(page, info, NESTING_SHOTS, "work-group", page.getByTestId("timeline"))

  await call(page, "chat-tools-batch", "completed", fixture("batch"))
  const batch = toolRow(page, "chat-tools-batch")
  const toggle = batch.locator(".tool-toggle").first()
  await expect(toggle).toHaveAttribute("aria-expanded", "true")
  const nested = batch.getByTestId("nested-call")
  await expect(nested).toHaveCount(5)
  for (const row of await nested.all()) expect(await borders(row)).toEqual(NO_BORDER)
  const failed = batch.locator('[data-testid="nested-call"][data-status="failed"]')
  await expect(failed.locator(":scope > .tool-header")).toHaveAttribute("data-tone", "failed")
  const failedColor = await alone.locator(".tool-qualifier").evaluate((node) => getComputedStyle(node).color)
  await expect(failed.locator(".tool-qualifier")).toHaveCSS("color", failedColor)
  const code = failed.getByTestId("code-block")
  await expect(code).toHaveAttribute("data-framed-by-parent", "true")
  expect(await borders(code)).toEqual(NO_BORDER)
  await failed.scrollIntoViewIfNeeded()
  await shoot(page, info, NESTING_SHOTS, "batch-with-error", batch)

  const first = nested.first().locator(".tool-toggle")
  const height = (await first.boundingBox())!.height
  if (touch) expect(height).toBeGreaterThanOrEqual(MIN_TOUCH_PX)
  else {
    const headers = nested.locator(":scope > .tool-header")
    for (const header of await headers.all()) expect((await header.boundingBox())!.height).toBeLessThanOrEqual(MAX_NESTED_ROW_PX)
  }
  await first.focus()
  await expect(first).toHaveAttribute("aria-expanded", "false")
  await page.keyboard.press("Enter")
  await expect(first).toHaveAttribute("aria-expanded", "true")
  await expect(nested.first().locator(".tool-body")).toBeVisible()
  await page.keyboard.press("Space")
  await expect(first).toHaveAttribute("aria-expanded", "false")
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true)
  await page.getByTestId("stop").click()
})

/** A failed batch, so a card open from the start, whose first call is an open batch of its own,
 * each of them too tall for the view. */
function longBatch() {
  const reads = Array.from({ length: STICKY_READS }, (_, index) => ({ tool: "file_read", effect: "read_only", summary: `notes-${index}.md`, status: "Success" }))
  const inner = { tool: "batch", effect: "mutating", summary: "inner batch", status: "Success", output: { Batch: { entries: reads, text: "" } } }
  return { ...fixture("batch"), output: { Batch: { entries: [inner, ...reads], text: "" } } }
}

/** Scrolls the timeline so the point `fraction` of the way down `element` sits at its top edge. */
async function scrollTo(element: Locator, fraction: number) {
  await element.evaluate((node, fraction) => {
    const list = node.closest<HTMLElement>('[data-testid="message-list"]')!
    const box = node.getBoundingClientRect()
    list.scrollTop += box.top + box.height * fraction - list.getBoundingClientRect().top
  }, fraction)
  await paint(element.page())
}

const edges = async (element: Locator) => {
  const box = (await element.boundingBox())!
  return { top: box.y, bottom: box.y + box.height }
}

/** Whether `header` draws over whatever scrolls under it, at the middle of its line. */
const onTop = (header: Locator) =>
  header.evaluate((node) => {
    const box = node.getBoundingClientRect()
    return node.contains(document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2))
  })

test("a card's header stays at the top while its body scrolls under it, a header inside pins below it, and both leave with their rows", async ({ page }, info) => {
  await start(page)
  await reply(page, "sticky-above", paragraphs("Earlier"))
  await call(page, STICKY_ID, "failed", longBatch())
  await reply(page, "sticky-below", paragraphs("Later"))
  const card = toolRow(page, STICKY_ID).getByTestId("tool-card")
  await expect(card).toHaveAttribute("data-frame", "card")
  await expect(card).toHaveAttribute("data-open", "true")
  const header = card.locator(":scope > .tool-header")
  const inner = card.getByTestId("nested-call").first()
  const innerHeader = inner.locator(":scope > .tool-header")
  await expect(innerHeader.locator(".tool-toggle")).toHaveAttribute("aria-expanded", "true")
  const list = page.getByTestId("message-list")
  await list.dispatchEvent("wheel", { deltaY: -1 })
  await expect(page.getByTestId("timeline")).toHaveAttribute("data-follow", "released")
  const view = await edges(list)

  await scrollTo(inner, 0.5)
  const pinned = await edges(header)
  expect(Math.abs(pinned.top - view.top)).toBeLessThan(EDGE_PX)
  await expect(header).toBeInViewport()
  expect(Math.abs((await edges(innerHeader)).top - pinned.bottom)).toBeLessThan(EDGE_PX)
  expect(await onTop(header)).toBe(true)
  expect(await onTop(innerHeader)).toBe(true)
  await shoot(page, info, STICKY_SHOTS, "nested-pinned")

  await scrollTo(inner, 0.995)
  expect(await onTop(header)).toBe(true)

  await scrollTo(card, 0.9)
  expect(Math.abs((await edges(header)).top - view.top)).toBeLessThan(EDGE_PX)
  expect(await onTop(header)).toBe(true)
  expect((await edges(innerHeader)).bottom).toBeLessThanOrEqual(pinned.bottom + EDGE_PX)

  await scrollTo(card, 1)
  expect((await edges(header)).bottom).toBeLessThanOrEqual(view.top + EDGE_PX)

  await scrollTo(card, 0.5)
  expect(Math.abs((await edges(header)).top - view.top)).toBeLessThan(EDGE_PX)
  await header.locator(".tool-toggle").click()
  await expect(card).toHaveAttribute("data-open", "false")
  await paint(page)
  await expect(header).toBeInViewport()
  expect((await edges(card)).top).toBeGreaterThanOrEqual(view.top - EDGE_PX)
  await page.getByTestId("stop").click()
})

function shotPath(info: TestInfo, scheme: string, name: string) {
  return join(process.env.E2E_ARTIFACTS!, "tools", `${info.project.name}-${scheme}-${name}.png`)
}

/** A file the model is still writing, `count` lines so far, as the server previews it. */
function drafted(count: number): Record<string, unknown> {
  const added = Array.from({ length: count }, (_, index) => `+export const line${index} = ${index}`).join("\n")
  const patch = `--- /dev/null\n+++ b/${WRITE_PATH}\n@@ -0,0 +1,${count} @@\n${added}\n`
  return {
    toolName: "file_write",
    card: WRITE_CARD,
    stage: "drafting",
    preview: { preview: null, size: null, body: null, roster: null, todos: null, delegations: [], complete: false, patch: [{ path: WRITE_PATH, patch, additions: count, deletions: 0 }] },
  }
}

const drafting = (page: Page, count: number) => update(page, { sessionUpdate: "tool_call_update", toolCallId: WRITE_ID, _meta: { caudra: drafted(count) } })
const atEnd = (scroller: Locator) => scroller.evaluate((node, slop) => node.scrollHeight - node.scrollTop - node.clientHeight <= slop, AT_END_PX)

async function scrollBox(page: Page, scroller: Locator, to: "start" | "end") {
  await scroller.evaluate((node, to) => { node.scrollTop = to === "start" ? 0 : node.scrollHeight }, to)
  await paint(page)
}

test("a file being written keeps its end in view until the reader scrolls back, and again once they scroll to it", async ({ page }) => {
  await start(page)
  await call(page, WRITE_ID, "pending", drafted(WRITE_LINES))
  const patch = toolRow(page, WRITE_ID).locator(".tool-patch")
  await expect(patch).toContainText(`line${WRITE_LINES - 1} =`)
  await paint(page)
  expect(await atEnd(patch)).toBe(true)

  await scrollBox(page, patch, "start")
  await drafting(page, WRITE_LINES * 2)
  await expect(patch).toContainText(`line${WRITE_LINES * 2 - 1} =`)
  await paint(page)
  expect(await patch.evaluate((node) => node.scrollTop)).toBe(0)

  await scrollBox(page, patch, "end")
  await drafting(page, WRITE_LINES * 3)
  await expect(patch).toContainText(`line${WRITE_LINES * 3 - 1} =`)
  await paint(page)
  expect(await atEnd(patch)).toBe(true)
  await page.getByTestId("stop").click()
})

type CopyPoint = { row: string; text: string; at?: number }

/** Selects between two points in the fixture replies and reads the resulting copy event. */
async function copied(page: Page, from: CopyPoint, to: CopyPoint) {
  await page.evaluate(({ from, to }) => {
    ;(document.activeElement as HTMLElement | null)?.blur()
    const point = ({ row, text, at }: CopyPoint, end: boolean): [Node, number] => {
      const walker = document.createTreeWalker(document.querySelector(`[data-row-key="agent:${row}"]`)!, NodeFilter.SHOW_TEXT)
      for (let node = walker.nextNode(); node; node = walker.nextNode()) {
        const index = node.textContent!.indexOf(text)
        if (index >= 0) return [node, index + (at ?? (end ? text.length : 0))]
      }
      throw new Error(`No text node in ${row} holds ${text}`)
    }
    document.getSelection()!.setBaseAndExtent(...point(from, false), ...point(to, true))
    const seen = window as unknown as { copiedEvent?: { text: string; prevented: boolean } }
    delete seen.copiedEvent
    document.addEventListener("copy", (event) => {
      seen.copiedEvent = { text: event.clipboardData!.getData("text/plain"), prevented: event.defaultPrevented }
    }, { once: true })
  }, { from, to })
  await page.keyboard.press("ControlOrMeta+c")
  return await page.waitForFunction(() => (window as unknown as { copiedEvent?: { text: string; prevented: boolean } }).copiedEvent).then((handle) => handle.jsonValue())
}

test("copying the conversation gives its Markdown, a section a row across rows", async ({ page }) => {
  await start(page)
  await reply(page, "copy-first", COPY_FIRST)
  await reply(page, "copy-second", COPY_SECOND)
  await expect(page.locator('[data-row-key="agent:copy-second"]')).toContainText("ls -la")

  const first = (text: string, at?: number) => ({ row: "copy-first", text, at })
  const second = (text: string) => ({ row: "copy-second", text })
  expect(await copied(page, first("Read "), first(" first."))).toEqual({ text: COPY_FIRST, prevented: true })
  expect(await copied(page, first("carefully"), first(" first.", 4))).toEqual({ text: "**carefully** fir", prevented: true })
  expect(await copied(page, first("Read "), second("then."))).toEqual({ text: `## Assistant\n\n${COPY_FIRST}\n\n---\n\n## Assistant\n\n${COPY_SECOND}`, prevented: true })
  expect(await copied(page, second("-la"), second("-la"))).toMatchObject({ prevented: false })
  await page.getByTestId("stop").click()
})

test("copying part of a table gives selected text, the whole table gives Markdown", async ({ page }) => {
  await start(page)
  await reply(page, "copy-table", `Before.\n\n${COPY_TABLE}\n\nAfter.`)
  await expect(page.locator('[data-row-key="agent:copy-table"] td').last()).toHaveText("42")
  const point = (text: string, at?: number) => ({ row: "copy-table", text, at })
  expect(await copied(page, point("Alpine", 2), point("Alpine", 5))).toEqual({ text: "pin", prevented: true })
  expect(await copied(page, point("Name", 4), point("Alpine", 0))).toEqual({ text: "Count", prevented: true })
  expect(await copied(page, point("42", 1), point("Name", 2))).toEqual({ text: "me\tCount\nAlpine\t4", prevented: true })
  expect(await copied(page, point("Name"), point("42"))).toEqual({ text: COPY_TABLE, prevented: true })
  expect(await copied(page, point("Before."), point("Alpine", 2))).toEqual({ text: "Before.\n\nName\tCount\nAl", prevented: true })
  await page.getByTestId("stop").click()
})
