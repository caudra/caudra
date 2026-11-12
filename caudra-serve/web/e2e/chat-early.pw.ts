import { test, expect, type Locator, type Page, type TestInfo } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFileSync } from "node:fs"
import { readFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { HOLD_PROMPT, HOLD_STATUS } from "./model"
import { ABANDONED_FINISHED, ARGUMENTS_CHANGED, EARLY_NOTE, PROVENANCE_LABELS, STATE_LABELS } from "../src/chat/tools/model"
import { ABANDON_REASONS, ABANDONED_EFFECTS, ADOPTED_NOTE, REVISED_NOTE } from "../src/chat/tools/provenance"
import { ALL_ABANDONED } from "../src/chat/tools/summary"

/** The recorded wire of one early turn, as `caudra-acp` sent it to a structured client: live, then on reload. */
const RECORDED = new URL("./fixtures/early/", import.meta.url)
const frames = (name: string) => readFileSync(new URL(name, RECORDED), "utf8").split("\n").filter((line) => line.trim() !== "")
const LIVE = frames("transcript.jsonl")
const REPLAY = frames("replay.jsonl")
const BATCH = frames("batch.jsonl")
/** Recorded lines, 1-based as `schema.md` cites them: the first early start, the reset, the adoptions, the end. */
const FIRST_EARLY_START = 4
const ABANDONED_AT = 15
const ADOPTED_AT = 28
/** The batch's own start in `batch.jsonl`, after the rows its stream started early. */
const BATCH_STARTED = 7
/** How far a redrafted row may differ in height from one drafted the first time. */
const REDRAFT_SLACK_PX = 8
/** Set before a reload, so that load answers with the recorded replay. */
const REPLAY_FLAG = "chat-early-replay"
/** The card hints the recorded early start of a shell call carries. */
const SHELL_CARD = JSON.parse(LIVE[FIRST_EARLY_START - 1]).params.update._meta.caudra.card

const REPLAYED_COST = "$0.75"
const REPLAYED_TOKENS = "140 in, 142 out"
const REPLAYED_PROMPT = "run the checks"
const SHOTS = "early"
/** A command long enough that no row has room for all of it. */
const LONG_COMMAND = `cargo nextest run --workspace --all-features --no-fail-fast -E 'test(/early_execution/) | test(/reload_parity/)' ${"--retries 0 ".repeat(6)}`.trim()
const SHELL_OUTPUT = JSON.parse(readFileSync(new URL("../src/chat/fixtures/structured/Shell.json", import.meta.url), "utf8")).output.Shell
const EXITED = { Shell: { ...SHELL_OUTPUT, exit_code: 1, stdout: "", stderr: "error: 1 test failed\n" } }
/** How much narrower than its own text a state word may measure and still show all of it. */
const SUBPIXEL = 0.5
const EXITED_WORD = "Exit 1"
/** State words a phone line always shows whole. */
const SHORT_STATE_WORDS: ReadonlySet<string> = new Set([PROVENANCE_LABELS.abandoned, EXITED_WORD])
/** A line with room for a row's verb, target floor and the state word's first word, never for the whole word. */
const SQUEEZED_LINE = "19rem"

interface EarlyWindow extends Window {
  earlySocket: WebSocket
}

/** Opens a session whose turn holds, so the recorded frames land in a running turn, and answers
 * the next load the page sends after `REPLAY_FLAG` is set with the recorded replay. */
async function start(page: Page) {
  await page.addInitScript(({ replay, flag }) => {
    const NativeSocket = WebSocket
    window.WebSocket = class extends NativeSocket {
      constructor(url: string | URL, protocols?: string | string[]) {
        super(url, protocols)
        if (String(url).includes("/api/acp?")) (window as unknown as EarlyWindow).earlySocket = this
      }
      send(data: Parameters<WebSocket["send"]>[0]) {
        super.send(data)
        const message = typeof data === "string" ? JSON.parse(data) : null
        if (message?.method !== "session/load" || sessionStorage.getItem(flag) === null) return
        sessionStorage.removeItem(flag)
        for (const line of replay) {
          const frame = JSON.parse(line)
          frame.params.sessionId = message.params.sessionId
          this.dispatchEvent(new MessageEvent("message", { data: JSON.stringify(frame) }))
        }
      }
    }
  }, { replay: REPLAY, flag: REPLAY_FLAG })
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
}

/** Hands the page recorded frames as if the server sent them to this session. The run id becomes
 * null, so a recorded run never stands in for the held one the page cancels at the end. */
async function heard(page: Page, lines: readonly string[]) {
  await page.evaluate((lines) => {
    const sessionId = decodeURIComponent(location.pathname.split("/").at(-1)!)
    for (const line of lines) {
      const frame = JSON.parse(line)
      frame.params.sessionId = sessionId
      if ("runId" in frame.params) frame.params.runId = null
      ;(window as unknown as EarlyWindow).earlySocket.dispatchEvent(new MessageEvent("message", { data: JSON.stringify(frame) }))
    }
  }, lines)
}

/** Recorded lines `from` to `to`, 1-based and inclusive. */
const lines = (from: number, to: number = LIVE.length) => LIVE.slice(from - 1, to)

/** A frame of `toolCallId` written by hand, in the recorded frames' shape. */
function said(toolCallId: string, status: string | null, caudra: Record<string, unknown>, title?: string): string {
  const sessionUpdate = title === undefined ? "tool_call_update" : "tool_call"
  const update = { sessionUpdate, toolCallId, ...(title === undefined ? {} : { title }), ...(status === null ? {} : { status }), _meta: { caudra: { toolName: "shell", card: SHELL_CARD, ...caudra } } }
  return JSON.stringify({ jsonrpc: "2.0", method: "session/update", params: { sessionId: "", update } })
}

function reply(messageId: string, text: string): string {
  return JSON.stringify({ jsonrpc: "2.0", method: "session/update", params: { sessionId: "", update: { sessionUpdate: "agent_message_chunk", messageId, content: { type: "text", text } } } })
}

/** A shell call written by hand: drafted with `command` as its preview, then started early. */
function earlyShell(id: string, command: string): string[] {
  const preview = { preview: command, size: null, body: null, roster: null, todos: null, patch: null, delegations: [], complete: true }
  return [said(id, null, { stage: "drafting", preview }, command), said(id, "in_progress", { stage: null, provenance: "early" })]
}

const callRow = (page: Page, target: string) => page.getByTestId("tool-card").filter({ has: page.locator(".tool-target", { hasText: target }) })

async function opened(row: Locator): Promise<Locator> {
  const toggle = row.locator(".tool-toggle").first()
  if ((await toggle.getAttribute("aria-expanded")) === "false") await toggle.click()
  await expect(toggle).toHaveAttribute("aria-expanded", "true")
  return row
}

async function stop(page: Page) {
  await page.getByTestId("stop").click()
}

test("an early call shows its chip, then reads as adopted, revised or abandoned, and a reload shows the same rows with the turn's cost", async ({ page }) => {
  await start(page)

  await heard(page, lines(1, FIRST_EARLY_START))
  const adopted = callRow(page, "cargo check")
  await expect(adopted.locator(".tool-chip")).toHaveText(PROVENANCE_LABELS.early)
  await expect(adopted.locator(".tool-chip")).toHaveAttribute("title", EARLY_NOTE)
  await expect(adopted).toHaveAttribute("data-status", "running")

  await heard(page, lines(FIRST_EARLY_START + 1, ABANDONED_AT))
  const abandoned = callRow(page, "cargo clippy")
  await expect(abandoned).toHaveAttribute("data-provenance", "abandoned")
  await expect(abandoned).toHaveAttribute("data-status", "cancelled")
  await expect(abandoned.locator(".tool-state")).toHaveAttribute("aria-label", PROVENANCE_LABELS.abandoned)
  await expect(abandoned.locator(".tool-header")).not.toHaveAttribute("data-tone", "failed")
  await opened(abandoned)
  await expect(abandoned.getByTestId("tool-provenance")).toContainText(ABANDON_REASONS.stream_reset)
  await expect(abandoned.getByTestId("tool-provenance")).toContainText(ABANDONED_EFFECTS.stopped)
  await expect(adopted.locator(".tool-chip")).toHaveText(PROVENANCE_LABELS.early)

  await heard(page, lines(ABANDONED_AT + 1, ADOPTED_AT))
  await expect(adopted.locator(".tool-chip")).toHaveCount(0)
  await expect(adopted).toHaveAttribute("data-provenance", "adopted")
  await expect((await opened(adopted)).getByTestId("tool-provenance")).toContainText(`${PROVENANCE_LABELS.adopted}${ADOPTED_NOTE}`)
  const revised = callRow(page, "cargo test")
  await expect(revised.locator(".tool-qualifier")).toHaveText(ARGUMENTS_CHANGED)
  await expect((await opened(revised)).getByTestId("tool-provenance")).toContainText(REVISED_NOTE)

  await heard(page, lines(ADOPTED_AT + 1))
  const retried = callRow(page, "cargo clippy")
  await expect(retried).toHaveCount(1)
  await expect(retried).toHaveAttribute("data-provenance", "ordinary")
  await expect(retried).toHaveAttribute("data-status", "succeeded")
  await expect(retried.getByTestId("tool-provenance")).toHaveCount(0)
  await expect(callRow(page, "cargo fmt")).toHaveAttribute("data-status", "succeeded")

  await page.evaluate((flag) => sessionStorage.setItem(flag, "1"), REPLAY_FLAG)
  await page.reload()
  const footer = page.getByTestId("turn-usage").filter({ hasText: REPLAYED_COST })
  await expect(footer).toContainText(REPLAYED_TOKENS)
  const revisedInFold = callRow(page, "cargo test")
  await expect(revisedInFold.locator(".tool-qualifier")).toHaveText(ARGUMENTS_CHANGED)
  await opened(page.getByTestId("work-group").filter({ has: revisedInFold }))
  await expect(callRow(page, "cargo check")).toHaveAttribute("data-provenance", "adopted")
  await expect(callRow(page, "cargo test")).toHaveAttribute("data-provenance", "adopted")
  await expect(callRow(page, "cargo test").locator(".tool-qualifier")).toHaveText(ARGUMENTS_CHANGED)
  await expect(callRow(page, "cargo clippy")).toHaveAttribute("data-provenance", "ordinary")
  await expect(callRow(page, "cargo fmt")).toHaveAttribute("data-status", "succeeded")
  await expect(page.getByText(REPLAYED_PROMPT, { exact: true })).toBeVisible()
  await stop(page)
})

/** Closes a row or a work group, so a shot shows it as it rests. */
async function closed(row: Locator) {
  const toggle = row.locator(".tool-toggle").first()
  if ((await toggle.getAttribute("aria-expanded")) === "true") await toggle.click()
  await expect(toggle).toHaveAttribute("aria-expanded", "false")
}

interface Line {
  icon: number
  target: number
  floor: number
  /** How much of the state word, and of its first word, the line shows, against their own widths. */
  shown: number
  whole: number
  leadShown: number
  lead: number
  /** Whether the part after the first word is cut within its own box. */
  restCut: boolean
  overflow: number
}

/** Measures a row's line, `width` wide if given. A part's own width is measured on a copy free to
 * take it, since an ellipsis can cut less than a pixel that `scrollWidth` rounds away. */
async function measured(row: Locator, width = ""): Promise<Line> {
  return row.locator(".tool-header").first().evaluate((header, width) => {
    const part = (name: string) => header.querySelector<HTMLElement>(name)!
    const [toggle, word, target, icon] = [".tool-toggle", ".tool-qualifier", ".tool-target", ".tool-icon"].map(part)
    const [lead, rest] = [...word.children] as HTMLElement[]
    const natural = (node: HTMLElement) => {
      const free = node.cloneNode(true) as HTMLElement
      free.style.cssText = "position: absolute; visibility: hidden; max-width: none; min-width: max-content"
      node.after(free)
      const size = free.getBoundingClientRect().width
      free.remove()
      return size
    }
    header.style.width = width
    const end = toggle.getBoundingClientRect().right - parseFloat(getComputedStyle(toggle).paddingRight)
    const shown = (node: HTMLElement) => Math.min(node.getBoundingClientRect().right, end) - node.getBoundingClientRect().left
    const line = { icon: icon.getBoundingClientRect().width, target: target.getBoundingClientRect().width, floor: parseFloat(getComputedStyle(target).minWidth), shown: shown(word), whole: natural(word), leadShown: shown(lead), lead: natural(lead), restCut: rest.clientWidth < rest.scrollWidth, overflow: toggle.scrollWidth - toggle.clientWidth }
    header.style.width = ""
    return line
  }, width)
}

/** Asserts a row keeps its icon, some of its target, and at least the first word of its state word,
 * within its line: the whole word wherever the line is `wide`, and short words everywhere. */
async function fits(row: Locator, qualifier: string, wide: boolean) {
  await expect(row.locator(".tool-qualifier").first()).toHaveText(qualifier)
  const line = await measured(row)
  expect(line.icon).toBeGreaterThan(0)
  expect(line.target).toBeGreaterThan(0)
  expect(line.overflow).toBeLessThanOrEqual(0)
  expect(line.leadShown).toBeGreaterThanOrEqual(line.lead - SUBPIXEL)
  if (wide || SHORT_STATE_WORDS.has(qualifier)) expect(line.shown).toBeGreaterThanOrEqual(line.whole - SUBPIXEL)
}

/** Asserts that a line too narrow for both keeps its target's floor and the state word's first word,
 * cuts only what follows it, keeps the whole text in the title and the state's name, and spills
 * nothing. */
async function squeezed(row: Locator, qualifier: string) {
  const line = await measured(row, SQUEEZED_LINE)
  await expect(row.locator(".tool-qualifier").first()).toHaveAttribute("title", qualifier)
  await expect(row.locator(".tool-state").first()).toHaveAttribute("aria-label", qualifier)
  expect(line.shown).toBeLessThan(line.whole - SUBPIXEL)
  expect(line.restCut).toBe(true)
  expect(line.leadShown).toBeGreaterThanOrEqual(line.lead - SUBPIXEL)
  expect(line.target).toBeGreaterThanOrEqual(line.floor - SUBPIXEL)
  expect(line.target).toBeGreaterThan(0)
  expect(line.icon).toBeGreaterThan(0)
  expect(line.overflow).toBeLessThanOrEqual(0)
}

/** Each early state, in the timeline around it, saved for a person to look at. */
test("early rows, for a person to look at", async ({ page }, info) => {
  const wide = !info.project.use.isMobile
  await start(page)
  const shoot = async (name: string, shown: Locator) => {
    await shown.evaluate((node) => node.scrollIntoView({ block: "center" }))
    await page.mouse.move(0, 0)
    for (const scheme of ["light", "dark"] as const) {
      await page.emulateMedia({ colorScheme: scheme })
      await page.evaluate(() => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))))
      await page.screenshot({ path: shotPath(info, scheme, name), animations: "disabled" })
    }
  }

  await heard(page, lines(1, FIRST_EARLY_START))
  await expect(callRow(page, "cargo check").locator(".tool-chip")).toHaveText(PROVENANCE_LABELS.early)
  await shoot("01-early-running", callRow(page, "cargo check"))

  await heard(page, lines(FIRST_EARLY_START + 1, ABANDONED_AT))
  const cutOff = await opened(callRow(page, "cargo clippy"))
  await expect(cutOff.getByTestId("tool-provenance")).toContainText(ABANDONED_EFFECTS.stopped)
  await shoot("02-abandoned-unfinished-open", cutOff)

  await heard(page, lines(ABANDONED_AT + 1, ADOPTED_AT))
  const adopted = await opened(callRow(page, "cargo check"))
  await expect(adopted.getByTestId("tool-provenance")).toContainText(ADOPTED_NOTE)
  await shoot("03-adopted-open", adopted)
  await closed(adopted)
  const revised = callRow(page, "cargo test")
  await expect(revised.getByTestId("tool-provenance")).toContainText(REVISED_NOTE)
  await fits(revised, ARGUMENTS_CHANGED, wide)
  await shoot("04-revised-open", revised)
  const [redraft, firstDraft] = await Promise.all(["cargo clippy", "cargo fmt"].map((target) => callRow(page, target).locator(".tool-body").evaluate((body) => body.getBoundingClientRect().height)))
  expect(Math.abs(redraft - firstDraft)).toBeLessThan(REDRAFT_SLACK_PX)
  await shoot("05-redraft-beside-first-draft", callRow(page, "cargo clippy"))
  await heard(page, lines(ADOPTED_AT + 1))

  const unclaimed = "shots-unclaimed"
  const cut = "shots-cut"
  const built = "shots-built"
  await heard(page, [
    reply("shots-between", "Three more checks."),
    ...earlyShell(unclaimed, "cargo doc"),
    said(unclaimed, "completed", { durationMs: 1800, output: { Plain: { text: "Documented 12 crates" } } }),
    ...earlyShell(cut, "cargo bench"),
    said(built, null, { stage: "drafting" }, "cargo build"),
    said(built, "in_progress", { stage: null }),
    said(built, "completed", { durationMs: 2400, output: { Plain: { text: "Finished dev profile" } } }),
    said(unclaimed, "completed", { provenance: "abandoned", abandoned: { reason: "not_claimed", finished: true }, stage: null, structuredOnly: true }),
    said(cut, "failed", { outcome: "cancelled", provenance: "abandoned", abandoned: { reason: "stream_reset", finished: false }, stage: null, structuredOnly: true }),
  ])
  const kept = callRow(page, "cargo doc")
  await fits(kept, ABANDONED_FINISHED, wide)
  await expect(kept.locator(".tool-toggle")).toHaveAttribute("aria-expanded", "false")
  await shoot("06-abandoned-finished-closed", kept)
  await opened(kept)
  await expect(kept.getByTestId("tool-provenance")).toContainText(ABANDON_REASONS.not_claimed)
  await expect(kept.getByTestId("tool-provenance")).toContainText(ABANDONED_EFFECTS.finished)
  await shoot("07-abandoned-finished-open", kept)
  await closed(kept)
  const mixed = page.getByTestId("work-group").filter({ has: kept })
  await closed(mixed)
  await expect(mixed.getByTestId("tool-card")).toHaveCount(1)
  await expect(mixed.locator(".tool-header").first().locator(".tool-state")).toHaveAttribute("aria-label", STATE_LABELS.succeeded)
  await shoot("08-folded-group", mixed)

  const [leftFinished, leftCut] = ["shots-left-a", "shots-left-b"]
  await heard(page, [
    reply("shots-left", "Two checks the response left."),
    ...earlyShell(leftFinished, "cargo udeps"),
    said(leftFinished, "completed", { durationMs: 900, output: { Plain: { text: "No unused dependencies" } } }),
    ...earlyShell(leftCut, "cargo deny"),
    said(leftFinished, "completed", { provenance: "abandoned", abandoned: { reason: "not_claimed", finished: true }, stage: null, structuredOnly: true }),
    said(leftCut, "failed", { outcome: "cancelled", provenance: "abandoned", abandoned: { reason: "stream_reset", finished: false }, stage: null, structuredOnly: true }),
  ])
  const allLeft = page.getByTestId("work-group").filter({ has: callRow(page, "cargo udeps") })
  await closed(allLeft)
  await expect(allLeft.locator(".tool-state").first()).toHaveAttribute("aria-label", ALL_ABANDONED)
  await shoot("09-all-abandoned-group", allLeft)

  const [longLeft, longRevised, longExited] = ["shots-long-left", "shots-long-revised", "shots-long-exited"]
  await heard(page, [
    reply("shots-long", "The same checks, written out in full."),
    ...earlyShell(longLeft, LONG_COMMAND),
    said(longLeft, "completed", { durationMs: 3100, output: { Plain: { text: "12 passed" } } }),
    said(longLeft, "completed", { provenance: "abandoned", abandoned: { reason: "not_claimed", finished: true }, stage: null, structuredOnly: true }),
    ...earlyShell(longRevised, `${LONG_COMMAND} --no-capture`),
    said(longRevised, "completed", { durationMs: 2900, output: { Plain: { text: "12 passed" } } }),
    said(longRevised, "completed", { provenance: "adopted", revised: true, stage: null, structuredOnly: true }),
    said(longExited, null, { stage: "drafting" }, `${LONG_COMMAND} --release`),
    said(longExited, "in_progress", { stage: null }),
    said(longExited, "completed", { durationMs: 4200, output: EXITED }),
  ])
  const longRows = page.getByTestId("work-group").filter({ has: callRow(page, "--no-capture") })
  await opened(longRows)
  const long = (suffix: string) => longRows.getByTestId("tool-card").filter({ has: page.locator(".tool-target", { hasText: suffix }) })
  const longLeftRow = longRows.locator('[data-testid="tool-card"][data-provenance="abandoned"]')
  await fits(longLeftRow, ABANDONED_FINISHED, wide)
  await squeezed(longLeftRow, ABANDONED_FINISHED)
  await fits(long("--no-capture"), ARGUMENTS_CHANGED, wide)
  await fits(long("--release"), EXITED_WORD, wide)
  await closed(long("--no-capture"))
  await closed(long("--release"))
  await shoot("10-long-commands", longRows)

  const stopped = "shots-stopped"
  await heard(page, [
    reply("shots-stopped", "Stopped mid-response."),
    ...earlyShell(stopped, "cargo miri test"),
    said(stopped, "failed", { outcome: "cancelled", durationMs: 700, stage: null }),
    said(stopped, "failed", { provenance: "abandoned", abandoned: { reason: "stream_reset", finished: true }, stage: null, structuredOnly: true }),
  ])
  const stoppedRow = await opened(callRow(page, "cargo miri test"))
  await fits(stoppedRow, PROVENANCE_LABELS.abandoned, wide)
  await expect(stoppedRow.getByTestId("tool-provenance")).toContainText(ABANDON_REASONS.other)
  await expect(stoppedRow.getByTestId("tool-provenance")).toContainText(ABANDONED_EFFECTS.stopped)
  await expect(stoppedRow.getByTestId("tool-provenance")).not.toContainText(ABANDON_REASONS.stream_reset)
  await shoot("11-stopped-then-abandoned-open", stoppedRow)

  const batch = page.locator('[data-testid="tool-card"][data-tool="batch"]')
  await heard(page, [reply("shots-batch", "Now a batch."), ...BATCH.slice(0, BATCH_STARTED)])
  await opened(batch)
  const children = batch.getByTestId("nested-call")
  await expect(children.locator('[data-chip="early"]')).toHaveCount(3)
  await expect(children).toHaveCount(4)
  await shoot("12-batch-early", batch)
  await heard(page, BATCH.slice(BATCH_STARTED))
  await expect(batch).toHaveAttribute("data-status", "succeeded")
  await expect(children).toHaveCount(4)
  const revisedChild = children.filter({ has: page.locator(".tool-qualifier", { hasText: ARGUMENTS_CHANGED }) })
  await expect(revisedChild.locator(".tool-header")).not.toHaveAttribute("data-tone", "failed")
  await fits(revisedChild, ARGUMENTS_CHANGED, wide)
  await fits(children.filter({ has: page.locator(".tool-target", { hasText: "d.rs" }) }), ABANDONED_FINISHED, wide)
  await shoot("13-batch-done", batch)

  await page.evaluate((flag) => sessionStorage.setItem(flag, "1"), REPLAY_FLAG)
  await page.reload()
  const footer = page.getByTestId("turn-usage").filter({ hasText: REPLAYED_COST })
  await expect(footer).toBeVisible()
  await shoot("14-reloaded-footer", footer)
  await stop(page)
})

function shotPath(info: TestInfo, scheme: string, name: string) {
  return join(process.env.E2E_ARTIFACTS!, SHOTS, `${info.project.name}-${scheme}-${name}.png`)
}
