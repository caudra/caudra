import { test, expect, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFileSync } from "node:fs"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

import { HOLD_PROMPT, HOLD_STATUS } from "./model"
import { closeConversation, delegationCard, openConversation, shoot, textsInOrder } from "./timeline"
import { askedBy } from "../src/chat/attention"
import { CHILD_STATES, NEEDS_ANSWER, NOT_SAVED_TEXT, OPEN_CONVERSATION, STOP_CHILD, STOPPING, STOPPING_CHILD } from "../src/chat/children/words"

/** The recorded wire of two children of one parent, as `caudra-acp` sent it to a Sessions client. */
const RECORDED = readFileSync(new URL("./fixtures/children/transcript.jsonl", import.meta.url), "utf8").split("\n").filter((line) => line.trim() !== "")
const RECORDED_PARENT = "ses_01m772kew8ehktxf3z3x4w7gy7"
/** Recorded lines, 1-based: the delegating calls and both children's first frames, the guided child's
 * next message and its call, the permission it asks, its resolution, and the child's last message. */
const STARTED = [3, 28] as const
const GUIDED = [32, 40] as const
const ASKED = 41
const RESOLVED = 44
const LAST_MESSAGE = 48
const FIRST = "tsk_find-the-callers"
const SECOND = "tsk_find-the-callers-2"
const THIRD = "tsk_find-the-callers-3"
const THIRD_LABEL = "Check the callers again"
const RESET_MESSAGE = "msg_01m772kht6etetw21907h3rd46"
const RESET_TEXT = "The final assumption is checked."
const REPLACEMENT_TEXT = "The replacement answer survived the reset."
const FAILURE = "The model provider refused the request."
const NESTED_CALL = "nested-guarded-call"
/** The recorded permission request's id, and the id of the one this spec writes. */
const RECORDED_ASK = 1000
const NESTED_ASK = 2000
const NESTED_TITLE = "Run native tool nested_mock"
/** Set before a reload, so the load and the reads that follow it answer with what this spec writes. */
const REPLAY_FLAG = "children-replay"
const CHILD_SHOTS = "p5-shots"

interface ReplayWindow extends Window {
  childSocket: WebSocket
}

/** A frame of the parent session `sessionId` or one of its children, written by hand. */
function event(sessionId: string, value: Record<string, unknown>): string {
  return JSON.stringify({ jsonrpc: "2.0", method: "_caudra/event", params: { sessionId, runId: null, event: value } })
}

function update(sessionId: string, value: Record<string, unknown>): string {
  return JSON.stringify({ jsonrpc: "2.0", method: "session/update", params: { sessionId, update: value } })
}

function notice(method: string, params: Record<string, unknown>): string {
  return JSON.stringify({ jsonrpc: "2.0", method, params })
}

/** The third child, delegated, started and ended before the page loads, with a saved page that says
 * its transcript was dropped. */
function droppedChild(parent: string) {
  const replay = [
    update(parent, { sessionUpdate: "tool_call", toolCallId: "third-child", title: THIRD_LABEL, status: "completed", _meta: { caudra: { toolName: "task" } } }),
    notice("_caudra/subagent/spawned", { sessionId: parent, subagentId: THIRD, description: THIRD_LABEL, childSessionId: `${parent}/${THIRD}`, parentToolCallId: "third-child" }),
    notice("_caudra/subagent/finished", { sessionId: parent, subagentId: THIRD, status: "completed", durationMs: 2400, tokensUsed: 512 }),
  ]
  const page = { taskId: THIRD, invocationId: "dropped-invocation", updates: [], nextCursor: null, prevCursor: null, total: 0, snapshotId: "dropped-snapshot", snapshotChanged: false, stableIds: true, start: 0, end: 0, saved: [], settled: [], finished: true, dropped: true }
  return { replay, page }
}

/** Opens a session whose turn holds, so recorded frames land in a running turn. A stop is never sent,
 * since the recorded children are not the server's, so a child asked to stop stays stopping. After
 * `REPLAY_FLAG` is set, the next load, once the server has replayed the session, is told of the
 * dropped child, and its reads answer with its dropped page. */
async function start(page: Page) {
  await page.addInitScript((flag) => {
    const NativeSocket = WebSocket
    window.WebSocket = class extends NativeSocket {
      constructor(url: string | URL, protocols?: string | string[]) {
        super(url, protocols)
        if (String(url).includes("/api/acp?")) (window as unknown as ReplayWindow).childSocket = this
      }
      send(data: Parameters<WebSocket["send"]>[0]) {
        const message = typeof data === "string" ? JSON.parse(data) : null
        if (message?.method === "_caudra/subagent/cancel") return
        const planned = sessionStorage.getItem(flag)
        if (planned !== null && message?.method === "_caudra/task/transcript") {
          const { page } = JSON.parse(planned)
          this.dispatchEvent(new MessageEvent("message", { data: JSON.stringify({ jsonrpc: "2.0", id: message.id, result: page }) }))
          return
        }
        super.send(data)
        if (planned === null || message?.method !== "session/load") return
        const afterLoad = (event: MessageEvent) => {
          const reply = JSON.parse(event.data)
          if (reply.id !== message.id || reply.method !== undefined) return
          this.removeEventListener("message", afterLoad)
          for (const line of JSON.parse(planned).replay as string[]) this.dispatchEvent(new MessageEvent("message", { data: line }))
        }
        this.addEventListener("message", afterLoad)
      }
    }
  }, REPLAY_FLAG)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  if (!(await page.getByTestId("cwd").isVisible())) await page.getByText("Advanced directory", { exact: true }).click()
  await page.getByTestId("cwd").fill(runtime.project)
  await page.getByTestId("new-session").click()
  await page.getByTestId("prompt").fill(HOLD_PROMPT)
  await page.getByTestId("send").click()
  await expect(page.getByText(HOLD_STATUS, { exact: true })).toBeVisible({ timeout: 15000 })
  return decodeURIComponent(new URL(page.url()).pathname.split("/").at(-1)!)
}

/** Hands the page frames as if the server sent them, the recorded parent's id made this session's. */
async function heard(page: Page, sessionId: string, lines: readonly string[]) {
  await page.evaluate((lines) => {
    for (const line of lines) (window as unknown as ReplayWindow).childSocket.dispatchEvent(new MessageEvent("message", { data: line }))
  }, lines.map((line) => {
    const frame = JSON.parse(line.replaceAll(RECORDED_PARENT, sessionId))
    if (frame.params && "runId" in frame.params) frame.params.runId = null
    return JSON.stringify(frame)
  }))
}

const recorded = (from: number, to: number = from) => RECORDED.slice(from - 1, to)

function card(page: Page, id: string): Locator {
  return delegationCard(page, { id })
}

test("recorded child sessions: an ask, a stream reset, a failure, and a dropped transcript", async ({ page }, info) => {
  test.setTimeout(120_000)
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const parent = await start(page)
  await heard(page, parent, recorded(...STARTED))
  for (const child of [FIRST, SECOND]) await expect(card(page, child)).toHaveAttribute("data-state", "working")

  await heard(page, parent, recorded(...GUIDED))
  await expect(card(page, FIRST).getByTestId("delegation-step")).toHaveCount(1)
  await heard(page, parent, recorded(ASKED))
  const seat = page.getByTestId("attention-seat")
  await expect(seat).toContainText(askedBy("Find the callers"))
  await expect(seat.getByRole("button", { name: OPEN_CONVERSATION, exact: true })).toBeVisible()
  await expect(page.getByTestId("inline-ask")).toHaveCount(0)
  await expect(card(page, FIRST)).toHaveAttribute("data-standing", NEEDS_ANSWER)
  await shoot(page, info, CHILD_SHOTS, "10-child-ask")
  // On a phone the seat covers the timeline's foot, so the card scrolls to the top and the shot takes the page.
  if (info.project.use.isMobile) await card(page, FIRST).evaluate((element) => element.scrollIntoView({ block: "start" }))
  await shoot(page, info, CHILD_SHOTS, "13-card-needs-answer", info.project.use.isMobile ? undefined : card(page, FIRST))
  await seat.getByRole("button", { name: OPEN_CONVERSATION, exact: true }).click()
  const first = page.locator(`[data-testid="child-view"][data-child="${FIRST}"]`)
  await expect(first.getByTestId("tool-card")).toHaveAttribute("data-status", "awaitingApproval")
  await heard(page, parent, [...recorded(RESOLVED, LAST_MESSAGE), notice("_caudra/request/resolved", { requestId: RECORDED_ASK })])
  await expect(seat).toHaveCount(0)
  await expect(first).toContainText(RESET_TEXT)

  await heard(page, parent, [
    event(`${parent}/${FIRST}`, { type: "stream_reset", messageId: RESET_MESSAGE }),
    update(`${parent}/${FIRST}`, { sessionUpdate: "agent_message_chunk", messageId: "replacement-message", content: { type: "text", text: REPLACEMENT_TEXT } }),
  ])
  await expect(first).not.toContainText(RESET_TEXT)
  await expect(first).toContainText(REPLACEMENT_TEXT)
  await closeConversation(first)

  const second = await openConversation(card(page, SECOND))
  await second.getByRole("button", { name: STOP_CHILD, exact: true }).click()
  await expect(second.getByRole("button", { name: STOPPING_CHILD, exact: true })).toBeDisabled()
  await closeConversation(second)
  await expect(card(page, SECOND)).toHaveAttribute("data-standing", STOPPING)
  await shoot(page, info, CHILD_SHOTS, "15-card-stopping", card(page, SECOND))

  await heard(page, parent, [notice("_caudra/subagent/finished", { sessionId: parent, subagentId: SECOND, status: "failed", durationMs: 1800, tokensUsed: 96, error: FAILURE })])
  const failed = card(page, SECOND)
  await expect(failed).toHaveAttribute("data-state", "failed")
  await expect(failed.getByTestId("delegation-error")).toHaveText(FAILURE)
  await expect(failed).toContainText(CHILD_STATES.failed)
  await failed.scrollIntoViewIfNeeded()
  await shoot(page, info, CHILD_SHOTS, "03-failed")

  const nested = JSON.stringify({ jsonrpc: "2.0", id: NESTED_ASK, method: "session/request_permission", params: { sessionId: parent, toolCall: { toolCallId: NESTED_CALL, title: NESTED_TITLE, kind: "other", _meta: { caudra: { stage: "awaitingApproval", subagentId: FIRST } } }, options: [{ optionId: "allow_once", name: "Allow once", kind: "allow_once" }] } })
  await heard(page, parent, [nested])
  await expect(seat).toContainText(NESTED_TITLE)
  await expect(seat).toContainText(askedBy("Find the callers"))
  await heard(page, parent, [notice("_caudra/request/resolved", { requestId: NESTED_ASK })])

  await page.evaluate(({ flag, plan }) => sessionStorage.setItem(flag, JSON.stringify(plan)), { flag: REPLAY_FLAG, plan: droppedChild(parent) })
  await page.reload()
  const dropped = await openConversation(card(page, THIRD))
  expect(await textsInOrder(page.getByTestId("message-list").locator('[data-testid="delegation-card"], [data-testid="user-message"]'))).toEqual([expect.stringContaining(HOLD_PROMPT), expect.stringContaining(THIRD_LABEL)])
  await expect(dropped.getByTestId("notice")).toHaveText(NOT_SAVED_TEXT)
  await shoot(page, info, CHILD_SHOTS, "12-dropped-transcript")
  expect(errors).toEqual([])
})
