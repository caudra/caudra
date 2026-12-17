import { test, expect, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFileSync } from "node:fs"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

import { HOLD_PROMPT, HOLD_STATUS } from "./model"
import { trayRows } from "./queue"
import { backToLatest, delegationCard, openConversation, revealEarlier, shoot } from "./timeline"
import { startSession } from "./actions"

const SHOTS = "p7-worst"
/** A token with no place to break, as a pasted hash, path or URL can be. */
const UNBROKEN = `sha256-${"0123456789abcdef".repeat(18)}`.slice(0, 300)
const LONG_PROMPT = `Check this build log. ${"The step before it passed, and this one printed more. ".repeat(68)}${UNBROKEN} ${"Then it stopped.".repeat(4)}`.slice(0, 4000)
const RTL_PROMPT = "راجع الملف 📄 ثم أخبرني بالنتيجة 👍🏽"
const RTL_REPLY = "בדקתי את הקובץ 👨‍👩‍👧‍👦 והכול תקין. The checks pass ✅"
const RTL_TARGET = "مستندات/تقرير-👀.md"
const DIFF_LINE = `const table = [${Array.from({ length: 400 }, (_, index) => `${index}`).join(",")}]`.padEnd(2000, " ").slice(0, 2000)
/** Enough of the long line to find it in the diff once it is drawn. */
const DIFF_LINE_SHOWN = 40
/** `COMPUTING` in `src/diff/pending.tsx`, which a spec cannot import. */
const COMPUTING = "Computing diff…"
const DIFF_COUNTS = "src/table.ts+1−1"
const LONG_TOOL = `mcp__${"an_integration_server_with_a_long_name_".repeat(3)}lookup`.slice(0, 120)
const QUEUED = 40
const CHILD_STEPS = 200
/** Already more steps than the card lists. */
const CHILD_STEPS_EARLY = 20
/** The recorded wire of two children of one parent, read here and never written. */
const CHILDREN = readFileSync(new URL("./fixtures/children/transcript.jsonl", import.meta.url), "utf8").split("\n").filter((line) => line.trim() !== "")
const CHILDREN_PARENT = "ses_01m772kew8ehktxf3z3x4w7gy7"
/** Recorded lines, 1-based: the delegating calls and both children's first frames. */
const CHILDREN_STARTED = 28
const CHILD = "tsk_find-the-callers"
/** The width a call's target keeps however long its verb is. */
const TARGET_FLOOR_PX = 48
/** Rows land on whole pixels, sizes need not. */
const SLACK_PX = 1

interface WorstWindow extends Window {
  worstSocket: WebSocket
}

async function start(page: Page): Promise<string> {
  await page.addInitScript(() => {
    const NativeSocket = WebSocket
    window.WebSocket = class extends NativeSocket {
      constructor(url: string | URL, protocols?: string | string[]) {
        super(url, protocols)
        if (String(url).includes("/api/acp?")) (window as unknown as WorstWindow).worstSocket = this
      }
      send(data: Parameters<WebSocket["send"]>[0]) {
        const message = typeof data === "string" ? JSON.parse(data) : null
        if (message?.method === "_caudra/subagent/cancel") return
        super.send(data)
      }
    }
  })
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, runtime.project)
  await page.getByTestId("prompt").fill(HOLD_PROMPT)
  await page.getByTestId("send").click()
  await expect(page.getByText(HOLD_STATUS, { exact: true })).toBeVisible({ timeout: 15000 })
  return decodeURIComponent(new URL(page.url()).pathname.split("/").at(-1)!)
}

async function heard(page: Page, frames: readonly unknown[]) {
  await page.evaluate((lines) => {
    for (const data of lines) (window as unknown as WorstWindow).worstSocket.dispatchEvent(new MessageEvent("message", { data }))
  }, frames.map((frame) => (typeof frame === "string" ? frame : JSON.stringify(frame))))
}

const update = (sessionId: string, value: Record<string, unknown>) => ({ jsonrpc: "2.0", method: "session/update", params: { sessionId, update: value } })
const text = (sessionId: string, role: string, messageId: string, body: string) => update(sessionId, { sessionUpdate: role, messageId, content: { type: "text", text: body } })

function call(sessionId: string, toolCallId: string, title: string, caudra: Record<string, unknown>) {
  return [
    update(sessionId, { sessionUpdate: "tool_call", toolCallId, title, status: "in_progress", _meta: { caudra } }),
    update(sessionId, { sessionUpdate: "tool_call_update", toolCallId, status: "completed", _meta: { caudra } }),
  ]
}

/** A tool with no card of its own, such as an MCP server's, whose name becomes its verb. */
const LONG_NAMED = { toolName: LONG_TOOL }
const READ = { toolName: "file_read", card: { collapsed: true, compact: false, write: false, row: true, live: null, label: "Read", family: "file_read" } }

/** Whether `element` holds its content in its own width, and lies inside the timeline's. */
async function fits(page: Page, element: Locator) {
  const list = (await page.getByTestId("message-list").boundingBox())!
  const box = (await element.boundingBox())!
  expect(await element.evaluate((node) => node.scrollWidth - node.clientWidth)).toBeLessThanOrEqual(SLACK_PX)
  expect(box.x).toBeGreaterThanOrEqual(list.x - SLACK_PX)
  expect(box.x + box.width).toBeLessThanOrEqual(list.x + list.width + SLACK_PX)
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true)
}

/** Whether something between `element` and the page scrolls it, so the page itself never has to. */
function ownScroller(element: Locator): Promise<boolean> {
  return element.evaluate((node) => {
    for (let parent = node.parentElement; parent && parent !== document.body; parent = parent.parentElement) {
      if (["auto", "scroll"].includes(getComputedStyle(parent).overflowY) && parent.scrollHeight > parent.clientHeight) return true
    }
    return false
  })
}

/**
 * Whether `element`'s text begins at the right end of its first line, as a right-to-left paragraph's does.
 * Asks of the first character rather than of the line's slack: a line the message's actions button
 * shortens, or one the fonts fill to both edges, has no slack to read the direction from.
 */
function startsRight(element: Locator, slack: number): Promise<boolean> {
  return element.evaluate((node, slack) => {
    const text = document.createTreeWalker(node, NodeFilter.SHOW_TEXT, { acceptNode: (each) => (each.textContent?.trim() ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_REJECT) }).nextNode()!
    const first = document.createRange()
    first.setStart(text, text.textContent!.search(/\S/))
    first.setEnd(text, first.startOffset + 1)
    const glyph = first.getBoundingClientRect()
    const all = document.createRange()
    all.selectNodeContents(node)
    const line = [...all.getClientRects()].filter((rect) => rect.width > 0 && (rect.top + rect.bottom) / 2 > glyph.top && (rect.top + rect.bottom) / 2 < glyph.bottom)
    return glyph.right >= Math.max(...line.map((rect) => rect.right)) - slack
  }, slack)
}

test("a long prompt with an unbroken token, right-to-left text with emoji, a 2,000-character diff line and a 120-character tool name stay inside the timeline", async ({ page }, info) => {
  const session = await start(page)

  await heard(page, [text(session, "user_message_chunk", "worst-prompt", LONG_PROMPT)])
  const prompt = page.getByTestId("user-message").filter({ hasText: UNBROKEN.slice(0, 40) })
  await expect(prompt).toBeVisible()
  await revealEarlier(page, prompt)
  await fits(page, prompt)
  await shoot(page, info, SHOTS, "01-long-prompt")

  await backToLatest(page)
  await heard(page, [
    text(session, "user_message_chunk", "worst-rtl", RTL_PROMPT),
    ...call(session, "worst-rtl-read", RTL_TARGET, READ),
    text(session, "agent_message_chunk", "worst-rtl-reply", RTL_REPLY),
  ])
  const rtlPrompt = page.getByTestId("user-message").filter({ hasText: RTL_PROMPT })
  const rtlReply = page.getByTestId("agent-message").filter({ hasText: RTL_REPLY })
  const rtlTarget = page.locator(".tool-target", { hasText: RTL_TARGET })
  for (const each of [rtlPrompt, rtlReply, rtlTarget]) await expect(each).toBeVisible()
  await fits(page, rtlPrompt)
  await fits(page, rtlReply)
  expect(await startsRight(rtlReply.locator("p"), SLACK_PX)).toBe(true)
  expect(await startsRight(rtlPrompt.locator("p"), SLACK_PX)).toBe(true)
  await shoot(page, info, SHOTS, "02-rtl-emoji")

  await backToLatest(page)
  const diff = { Diff: { path: "src/table.ts", before: "const table = []\n", after: `${DIFF_LINE}\n`, summary: `--- a/src/table.ts\n+++ b/src/table.ts\n@@ -1 +1 @@\n-const table = []\n+${DIFF_LINE}` } }
  await heard(page, [
    text(session, "agent_message_chunk", "worst-diff-before", "Widening the table."),
    ...call(session, "worst-diff", "src/table.ts", { toolName: "file_edit", card: { collapsed: false, compact: false, write: true, row: false, live: null, label: "Edit", family: "file_edit" }, output: diff }),
  ])
  const diffCard = page.locator('[data-row-key$="tool:worst-diff"] [data-testid="tool-card"]')
  await expect(diffCard).toBeVisible()
  const diffBody = diffCard.getByRole("region", { name: /^Diff for / })
  await expect(diffBody).toContainText(DIFF_LINE.slice(0, DIFF_LINE_SHOWN))
  await expect(diffCard).not.toContainText(COMPUTING)
  await expect(diffCard.locator(".tool-change-roster")).toHaveText(DIFF_COUNTS)
  const inlineDiff = diffCard.getByTestId("change-diff")
  await expect(inlineDiff).toHaveCSS("border-width", "0px")
  await expect(inlineDiff).toHaveCSS("border-radius", "0px")
  expect(await diffBody.evaluate((body) => body.scrollWidth > body.clientWidth || [...body.querySelectorAll("*")].some((node) => node.scrollWidth > node.clientWidth))).toBe(true)
  await fits(page, diffCard)
  await shoot(page, info, SHOTS, "03-long-diff-line")

  await backToLatest(page)
  await heard(page, [
    text(session, "agent_message_chunk", "worst-tool-before", "A call whose name is its verb."),
    ...call(session, "worst-tool", "lookup", LONG_NAMED),
    text(session, "agent_message_chunk", "worst-tool-after", "Done."),
  ])
  const header = page.locator('[data-row-key$="tool:worst-tool"] .tool-header')
  await expect(header).toBeVisible()
  await fits(page, header)
  await expect(header.locator(".tool-state")).toBeInViewport()
  expect((await header.locator(".tool-target").boundingBox())!.width).toBeGreaterThanOrEqual(TARGET_FLOOR_PX)
  expect(await header.locator(".tool-verb").evaluate((verb) => getComputedStyle(verb).textOverflow === "ellipsis" && verb.scrollWidth > verb.clientWidth)).toBe(true)
  await shoot(page, info, SHOTS, "04-long-tool-name")
  await page.getByTestId("stop").click()
})

test("forty queued prompts scroll inside the queue, and the message box stays in reach", async ({ page }, info) => {
  test.setTimeout(120_000)
  const phone = info.project.use.isMobile === true
  await start(page)
  const input = page.getByTestId("prompt")
  for (let index = 1; index <= QUEUED; index++) {
    await input.fill(`Queued prompt ${index}: ${"check the next part of the build ".repeat(3)}`)
    await input.press("Enter")
    await expect(input).toHaveValue("")
  }
  if (!phone) await expect(input).toBeInViewport()
  const rows = await trayRows(page, phone)
  await expect(rows).toHaveCount(QUEUED)
  expect(await ownScroller(rows.filter({ hasText: "Queued prompt 1:" }))).toBe(true)
  expect(await page.evaluate(() => document.documentElement.scrollHeight <= innerHeight && document.documentElement.scrollWidth <= innerWidth)).toBe(true)
  await shoot(page, info, SHOTS, "05-forty-queued")
  const last = rows.filter({ hasText: `Queued prompt ${QUEUED}:` })
  await last.scrollIntoViewIfNeeded()
  await expect(last).toBeInViewport()
  if (phone) {
    await page.keyboard.press("Escape")
    await expect(page.getByRole("dialog", { name: /^Queue/ })).toHaveCount(0)
  }
  await expect(input).toBeInViewport()
  await input.click()
  await expect(input).toBeFocused()
  await page.getByTestId("stop").click()
})

test("a child of two hundred steps keeps its card the size it had at twenty, and its conversation inside the view", async ({ page }, info) => {
  test.setTimeout(120_000)
  const session = await start(page)
  await heard(page, CHILDREN.slice(0, CHILDREN_STARTED).map((line) => {
    const frame = JSON.parse(line.replaceAll(CHILDREN_PARENT, session))
    if (frame.params && "runId" in frame.params) frame.params.runId = null
    return frame
  }))
  const card = delegationCard(page, { id: CHILD })
  await expect(card).toBeVisible()
  const child = `${session}/${CHILD}`
  const steps = (from: number, to: number) => [
    ...Array.from({ length: to - from }, (_, offset) => {
      const index = from + offset
      return [
        ...call(child, `worst-step-${index}`, `src/module-${index}.ts`, READ),
        ...(index % 10 === 9 ? [text(child, "agent_message_chunk", `worst-step-note-${index}`, `Read ${index + 1} files so far.`)] : []),
      ]
    }).flat(),
    { jsonrpc: "2.0", method: "_caudra/subagent/progress", params: { sessionId: session, subagentId: CHILD, durationMs: 90_000, turnCount: to, toolCallCount: to, tokensUsed: to * 12_000, activity: "responding" } },
  ]
  await heard(page, steps(0, CHILD_STEPS_EARLY))
  const recent = card.locator('.delegation-steps[data-depth="0"]')
  await expect(recent).toContainText(`src/module-${CHILD_STEPS_EARLY - 1}.ts`)
  const early = (await card.boundingBox())!.height
  await heard(page, steps(CHILD_STEPS_EARLY, CHILD_STEPS))
  await expect(recent).toContainText(`src/module-${CHILD_STEPS - 1}.ts`)
  expect(Math.abs((await card.boundingBox())!.height - early)).toBeLessThanOrEqual(SLACK_PX)
  await fits(page, card)
  await shoot(page, info, SHOTS, "06-child-card")

  const view = await openConversation(card)
  await expect(view.getByText(`Read ${CHILD_STEPS} files so far.`, { exact: true })).toBeVisible()
  const viewList = view.getByTestId("message-list")
  expect(await viewList.evaluate((node) => node.scrollWidth <= node.clientWidth && node.scrollHeight > node.clientHeight)).toBe(true)
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true)
  await shoot(page, info, SHOTS, "07-child-view")
})
