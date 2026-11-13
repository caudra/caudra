import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

import { lastLogged, loggedSince } from "./actions"
import { HOLD_PROMPT, HOLD_STATUS, IMAGE_PROMPT, IMAGE_REPLY, QUEUE_PROMPT, QUEUE_REPLY, STEER_PROMPT, STEER_REPLY } from "./model"
import { LIST_TOP_PX } from "../src/chat/follow"
import { backToLatest, revealEarlier, shoot } from "./timeline"

const CODE_LINES = 2100
const DELTAS = 12
const SCROLL_SLOP = 3
const END_SLOP = 80
const REPLY_WAIT_MS = 15_000
/** Rows land on whole pixels, the list's sizes need not. */
const TOP_SLOP_PX = 1
const LONG_REPLY_PARAGRAPHS = 30
const FIND_HIT = "Second turn paragraph 0."
const SECOND_TURN = "Go to turn 2"
const READ_CARD = { collapsed: true, compact: false, write: false, row: true, live: null, label: "Read", family: "file_read" }
const FIRST_RUN = ["fold-r1", "fold-r2"]
const SECOND_RUN = ["fold-r3", "fold-r4"]
const READING = "Fold paragraph 4."
const ELSEWHERE = "A prompt sent from the terminal."
const SHOTS = "p7-fold"
const ASK_SHOTS = "p7-seat"
const ASK_CARD = { collapsed: true, compact: false, write: false, row: true, live: null, label: "Run", family: "shell" }
const ASK_COMMAND = "./deploy.sh --dry-run"
const SEAT_READING = "Seat paragraph 6."

interface StreamWindow extends Window {
  streamSocket: WebSocket
  frozenChanges: number
  streamObserver: MutationObserver
}

async function start(page: Page, prompt = HOLD_PROMPT, reply = HOLD_STATUS) {
  await page.addInitScript(() => {
    const NativeSocket = WebSocket
    window.WebSocket = class extends NativeSocket {
      constructor(url: string | URL, protocols?: string | string[]) {
        super(url, protocols)
        if (String(url).includes("/api/acp?")) (window as unknown as StreamWindow).streamSocket = this
      }
    }
  })
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  if (!await page.getByTestId("cwd").isVisible()) await page.getByText("Advanced directory", { exact: true }).click()
  await page.getByTestId("cwd").fill(runtime.project)
  await page.getByTestId("new-session").click()
  await send(page, prompt, reply)
}

async function send(page: Page, prompt: string, reply: string) {
  await page.getByTestId("prompt").fill(prompt)
  await page.getByTestId("send").click()
  await expect(page.getByText(reply, { exact: true })).toBeVisible({ timeout: REPLY_WAIT_MS })
}

const paragraphs = (label: string) => Array.from({ length: LONG_REPLY_PARAGRAPHS }, (_, i) => `${label} paragraph ${i}.\n\n`).join("")

/** How far below the view's top the row holding `text` starts, or null while it is not drawn. */
function topGap(page: Page, text: string): Promise<number | null> {
  return page.getByTestId("message-list").evaluate((scroller, text) => {
    const row = [...scroller.querySelectorAll<HTMLElement>("[data-row-key]")].find((candidate) => candidate.textContent?.includes(text))
    return row === undefined ? null : row.getBoundingClientRect().top - scroller.getBoundingClientRect().top
  }, text)
}

/** Waits until the row holding `text` starts `gap` below the view's top. */
async function startsAt(page: Page, text: string, gap = LIST_TOP_PX) {
  await expect.poll(async () => Math.abs(((await topGap(page, text)) ?? Infinity) - gap)).toBeLessThan(TOP_SLOP_PX)
}

const sessionOf = (page: Page) => decodeURIComponent(new URL(page.url()).pathname.split("/").at(-1)!)

/** Hands the page a JSON-RPC frame as if the server sent it. */
async function frame(page: Page, message: Record<string, unknown>) {
  await page.evaluate((message) => {
    ;(window as unknown as StreamWindow).streamSocket.dispatchEvent(new MessageEvent("message", { data: JSON.stringify(message) }))
  }, message)
}

/** Hands the page `update` as if the server sent it about the open session. */
const tell = (page: Page, update: Record<string, unknown>) => frame(page, { jsonrpc: "2.0", method: "session/update", params: { sessionId: sessionOf(page), update } })

async function say(page: Page, text: string, id = "stream-polish", role = "agent_message_chunk") {
  await tell(page, { sessionUpdate: role, messageId: id, content: { type: "text", text } })
}

/** Runs the reads `ids` to the end, which join one run under a sentence. */
async function reads(page: Page, ids: string[]) {
  for (const id of ids)
    await tell(page, { sessionUpdate: "tool_call", toolCallId: id, title: id, status: "in_progress", _meta: { caudra: { toolName: "file_read", card: READ_CARD } } })
  for (const id of ids) await tell(page, { sessionUpdate: "tool_call_update", toolCallId: id, status: "completed" })
}

/** A command that waits for approval near the end of the transcript, and the server's ask about it. */
async function asks(page: Page, callId: string, requestId: string) {
  const toolCall = { toolCallId: callId, title: ASK_COMMAND, kind: "execute", _meta: { caudra: { toolName: "shell", stage: "awaitingApproval", card: ASK_CARD } } }
  await tell(page, { sessionUpdate: "tool_call", ...toolCall, status: "pending" })
  await frame(page, { jsonrpc: "2.0", id: requestId, method: "session/request_permission", params: { sessionId: sessionOf(page), toolCall, options: [{ optionId: "allow_once", name: "Allow once", kind: "allow_once" }] } })
}

const resolved = (page: Page, requestId: string) => frame(page, { jsonrpc: "2.0", method: "_caudra/request/resolved", params: { requestId } })

const run = (page: Page, first: string) => page.locator(`[data-row-key="work:tool:${first}"] [data-testid="work-group"]`)

async function paint(page: Page) {
  await page.evaluate(() => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))))
}

async function atEnd(page: Page) {
  await expect.poll(() => page.getByTestId("message-list").evaluate((node) => node.scrollHeight - node.clientHeight - node.scrollTop)).toBeLessThan(END_SLOP)
}

test("streaming follows, releases across late media sizes, resumes, and saved text never fades", async ({ page }) => {
  await start(page)
  await say(page, "![Earlier image](missing.png)\n\n```mermaid\nflowchart LR\n A --> B\n```", "earlier-media")
  await say(page, Array.from({ length: 30 }, (_, i) => `Reading paragraph ${i}.\n\n`).join(""))
  await expect(page.getByText("Reading paragraph 29.", { exact: true })).toBeVisible()
  await atEnd(page)
  await say(page, "```typescript\nconst answer = 42\n")
  await expect(page.locator(".code-token[style]").first()).toBeAttached()
  await atEnd(page)
  const reading = page.getByText("Reading paragraph 8.", { exact: true })
  await revealEarlier(page, reading)
  await page.getByTestId("message-list").evaluate((node) => {
    node.dispatchEvent(new WheelEvent("wheel", { deltaY: -1, bubbles: true }))
    node.scrollTop = 350
  })
  await expect(page.getByTestId("timeline")).toHaveAttribute("data-follow", "released")
  await paint(page)
  const before = await page.getByTestId("message-list").evaluate((node) => node.scrollTop)
  for (let i = 0; i < DELTAS; i++) {
    await say(page, `const value${i} = ${i}\n`)
    await paint(page)
  }
  const after = await page.getByTestId("message-list").evaluate((node) => node.scrollTop)
  expect(Math.abs(after - before)).toBeLessThan(SCROLL_SLOP)
  // Deterministic late layout, through the same ResizeObserver as image decode
  // and diagram completion. The row above the reader must remain anchored.
  const marker = page.getByText("Reading paragraph 8.", { exact: true })
  const markerBefore = await marker.boundingBox()
  await page.getByRole("button", { name: "Open image: Earlier image" }).evaluate((node) => { node.style.height = "420px" })
  await paint(page)
  await expect.poll(async () => Math.abs((await marker.boundingBox())!.y - markerBefore!.y)).toBeLessThan(SCROLL_SLOP)
  await say(page, "```\n\n![Later image](missing-later.png)\n\nTail marker.")
  await page.getByRole("button", { name: "Open image: Later image" }).evaluate((node) => { node.style.height = "360px" })
  await paint(page)
  await expect(page.getByTestId("timeline")).toHaveAttribute("data-follow", "released")
  await backToLatest(page)
  await expect(page.getByText("Tail marker.", { exact: true })).toBeVisible()
  await atEnd(page)
  await page.getByTestId("stop").click()
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
  await page.reload()
  await expect(page.getByTestId("prompt")).toBeVisible()
  expect(await page.locator(".markdown[data-streaming]").count()).toBe(0)
  expect(await page.locator(".markdown > *").evaluateAll((nodes) => nodes.some((node) => getComputedStyle(node).animationName.includes("stream-reveal")))).toBe(false)
})

test("thousands of code lines keep completed DOM unchanged per delta", async ({ page }, info) => {
  await start(page)
  const source = Array.from({ length: CODE_LINES }, (_, i) => `const value${i} = ${i}\n`).join("")
  await say(page, `\n\n\`\`\`typescript\n${source}`)
  const reply = page.getByTestId("agent-message").filter({ has: page.getByTestId("code-block") })
  await expect(reply).toBeVisible()
  for (let pageNumber = 0; pageNumber < 10; pageNumber++) {
    const more = reply.getByTestId("show-more")
    if (await more.count()) await more.last().click()
  }
  await expect(reply.locator("pre code > span")).toHaveCount(CODE_LINES)
  await expect.poll(() => reply.locator(".code-token[style]").count()).toBeGreaterThan(CODE_LINES)
  await reply.evaluate((node) => {
    const state = window as unknown as StreamWindow
    state.frozenChanges = 0
    const frozen = [...node.querySelectorAll("pre code > span")].slice(0, -1)
    state.streamObserver = new MutationObserver((records) => { state.frozenChanges += records.length })
    for (const line of frozen) state.streamObserver.observe(line, { subtree: true, attributes: true, childList: true, characterData: true })
  })
  for (let i = 0; i < DELTAS; i++) {
    await say(page, `const appended${i} = ${i}\n`)
    await expect(reply.locator("pre code > span")).toHaveCount(CODE_LINES + i + 1)
  }
  await paint(page)
  const mutations = await page.evaluate(() => {
    const state = window as unknown as StreamWindow
    state.streamObserver.disconnect()
    return state.frozenChanges
  })
  expect(mutations).toBe(0)
  console.log(`${info.project.name}: ${CODE_LINES} code lines, ${DELTAS} deltas, ${mutations} completed-line mutations`)
  await page.emulateMedia({ reducedMotion: "reduce" })
  expect(await reply.locator(".markdown > *").evaluateAll((nodes) => nodes.every((node) => getComputedStyle(node).animationName === "none"))).toBe(true)
  await page.emulateMedia({ reducedMotion: "no-preference" })
  await page.evaluate(() => document.documentElement.setAttribute("data-reduced-effects", ""))
  expect(await reply.locator(".markdown > *").evaluateAll((nodes) => nodes.every((node) => getComputedStyle(node).animationName === "none"))).toBe(true)
  await page.getByTestId("stop").click()
})

test("a held prompt, a turn jump, a find hit and a reopened view keep the list's top room above the row", async ({ page }, info) => {
  await start(page, STEER_PROMPT, STEER_REPLY)
  await startsAt(page, STEER_PROMPT)
  await say(page, paragraphs("First turn"), "first-turn-more")
  await send(page, IMAGE_PROMPT, IMAGE_REPLY)
  await startsAt(page, IMAGE_PROMPT)
  await say(page, paragraphs("Second turn"), "second-turn-more")
  await send(page, QUEUE_PROMPT, QUEUE_REPLY)
  await atEnd(page)

  if (info.project.use.isMobile !== true) {
    await page.getByRole("button", { name: SECOND_TURN, exact: true }).click()
    await expect(page.getByTestId("timeline")).toHaveAttribute("data-follow", "released")
    await startsAt(page, IMAGE_PROMPT)
    await backToLatest(page)
    await atEnd(page)
  }
  await page.keyboard.press("ControlOrMeta+f")
  const find = page.getByRole("textbox", { name: "Find in conversation" })
  await find.fill(FIND_HIT)
  await find.press("Enter")
  await startsAt(page, FIND_HIT)
  await find.press("Escape")
  await expect(find).toHaveCount(0)
  await paint(page)
  const left = (await topGap(page, FIND_HIT))!

  const session = sessionOf(page)
  await page.locator(`[data-testid="chat-tab"][data-session-id="${session}"]`).locator("..").getByTestId("close-tab").click()
  await expect(page.getByTestId("message-list")).toHaveCount(0)
  if (info.project.use.isMobile === true) await page.getByRole("button", { name: "Toggle Sidebar", exact: true }).click()
  await page.locator(`[data-testid="session-row"][data-session-id="${session}"]`).click()
  await expect(page.getByTestId("prompt")).toBeVisible()
  await startsAt(page, FIND_HIT, left)
})

test("work open only because it ran folds when the next prompt starts, without moving the row the reader is on, and a run opened by hand stays open", async ({ page }, info) => {
  await start(page)
  await reads(page, FIRST_RUN)
  await expect(run(page, FIRST_RUN[0])).toHaveAttribute("data-open", "true")
  await say(page, paragraphs("Fold"), "fold-reply")
  await reads(page, SECOND_RUN)
  await say(page, "Read two more.", "fold-after")
  const toggle = run(page, SECOND_RUN[0]).locator("> .tool-header .tool-toggle")
  await toggle.click()
  await toggle.click()
  await expect(run(page, SECOND_RUN[0])).toHaveAttribute("data-open", "true")

  const reading = page.getByText(READING, { exact: true })
  await revealEarlier(page, reading)
  await reading.evaluate((node) => node.scrollIntoView({ block: "start" }))
  await paint(page)
  const before = (await reading.boundingBox())!.y
  await say(page, ELSEWHERE, "elsewhere", "user_message_chunk")
  await expect(page.getByTestId("timeline")).toHaveAttribute("data-follow", "released")
  await expect(run(page, FIRST_RUN[0])).toHaveAttribute("data-open", "false")
  await paint(page)
  expect(Math.abs((await reading.boundingBox())!.y - before)).toBeLessThan(SCROLL_SLOP)

  await run(page, FIRST_RUN[0]).evaluate((node) => node.scrollIntoView({ block: "center" }))
  await shoot(page, info, SHOTS, "01-folded-run")
  await backToLatest(page)
  await expect(run(page, SECOND_RUN[0])).toHaveAttribute("data-open", "true")
  await page.getByTestId("stop").click()
})

test("a run the reader looks at when the next prompt starts stays open, and folds once scrolled away without moving the row then in view", async ({ page }, info) => {
  await start(page)
  await reads(page, FIRST_RUN)
  await say(page, paragraphs("Fold"), "fold-reply")
  const looked = run(page, FIRST_RUN[0])
  const calls = looked.getByTestId("tool-card")
  await revealEarlier(page, looked)
  await looked.evaluate((node) => node.scrollIntoView({ block: "center" }))
  await paint(page)

  const seq = await lastLogged(page)
  await say(page, ELSEWHERE, "elsewhere", "user_message_chunk")
  await expect.poll(async () => (await loggedSince(page, seq)).some((entry) => entry.msg.sessionUpdate === "user_message_chunk")).toBe(true)
  await paint(page)
  await paint(page)
  await expect(looked).toHaveAttribute("data-open", "true")
  await expect(calls).toHaveCount(FIRST_RUN.length)
  for (const call of await calls.all()) await expect(call).toBeInViewport()
  await shoot(page, info, SHOTS, "03-held-in-view")

  const reading = page.getByText(READING, { exact: true })
  const before = await reading.evaluate((node) => {
    node.scrollIntoView({ block: "start" })
    return node.getBoundingClientRect().y
  })
  await expect(looked).toHaveAttribute("data-open", "false")
  await paint(page)
  expect(Math.abs((await reading.boundingBox())!.y - before)).toBeLessThan(SCROLL_SLOP)

  await revealEarlier(page, looked)
  await looked.evaluate((node) => node.scrollIntoView({ block: "center" }))
  await expect(looked).toHaveAttribute("data-open", "false")
  await expect(calls).toHaveCount(0)
  await page.getByTestId("stop").click()
})

test("an ask about a call near the end leaves the call in view above the seat while following, and moves nothing once the reader has let go", async ({ page }, info) => {
  await start(page)
  await say(page, paragraphs("Seat"), "seat-reply")
  const list = page.getByTestId("message-list")
  const seat = page.getByTestId("attention-seat")
  const composer = page.getByTestId("prompt")

  await asks(page, "seat-call-1", "seat-ask-1")
  await expect(seat).toBeVisible()
  const asked = page.locator('[data-row-key$="tool:seat-call-1"] [data-testid="tool-card"]')
  await expect(async () => {
    const [card, view, above, below] = await Promise.all([asked, list, seat, composer].map((each) => each.boundingBox()))
    expect(card!.y).toBeGreaterThanOrEqual(view!.y)
    expect(card!.y + card!.height).toBeLessThanOrEqual(Math.min(view!.y + view!.height, above!.y, below!.y) + TOP_SLOP_PX)
  }).toPass()
  await shoot(page, info, ASK_SHOTS, "01-asked-while-following")
  await resolved(page, "seat-ask-1")
  await expect(seat).toHaveCount(0)

  const reading = page.getByText(SEAT_READING, { exact: true })
  await revealEarlier(page, reading)
  await reading.evaluate((node) => node.scrollIntoView({ block: "center" }))
  await paint(page)
  const before = { top: await list.evaluate((node) => node.scrollTop), y: (await reading.boundingBox())!.y }
  await asks(page, "seat-call-2", "seat-ask-2")
  await expect(seat).toBeVisible()
  await paint(page)
  await expect(page.getByTestId("timeline")).toHaveAttribute("data-follow", "released")
  expect(Math.abs((await list.evaluate((node) => node.scrollTop)) - before.top)).toBeLessThan(SCROLL_SLOP)
  expect(Math.abs((await reading.boundingBox())!.y - before.y)).toBeLessThan(SCROLL_SLOP)
  await resolved(page, "seat-ask-2")
  await page.getByTestId("stop").click()
})
