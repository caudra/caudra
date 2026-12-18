import { test, expect, type Locator, type Page, type TestInfo } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFileSync } from "node:fs"
import { readFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { HOLD_PROMPT, HOLD_STATUS } from "./model"
import { ABANDONED_FINISHED, ARGUMENTS_CHANGED, EARLY_NOTE, PROVENANCE_LABELS, RESULT_TOKENS, STARTED_LABELS, STATE_LABELS } from "../client/src/chat/tools/model"
import { ABANDON_REASONS, ABANDONED_EFFECTS, REVISED_NOTE } from "../src/chat/tools/provenance"
import { ALL_ABANDONED } from "../client/src/chat/tools/summary"
import { TURN_DETAILS, TURN_LABELS } from "../client/src/chat/turn/facts"
import { startSession } from "./actions"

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
const REPLAYED_INPUT = "140"
const REPLAYED_DURATION = "1.2s"
const REPLAYED_PROMPT = "run the checks"
const SHOTS = "early"
/** A command long enough that no row has room for all of it. */
const LONG_COMMAND = `cargo nextest run --workspace --all-features --no-fail-fast -E 'test(/early_execution/) | test(/reload_parity/)' ${"--retries 0 ".repeat(6)}`.trim()
const SHELL_OUTPUT = JSON.parse(readFileSync(new URL("../src/chat/fixtures/structured/Shell.json", import.meta.url), "utf8")).output.Shell
const EXITED = { Shell: { ...SHELL_OUTPUT, exit_code: 1, stdout: "", stderr: "error: 1 test failed\n" } }
const FILTERED = JSON.parse(readFileSync(new URL("../src/chat/fixtures/structured/body-shell.json", import.meta.url), "utf8")).output
const FILTERED_COMMAND = "cargo test --lib"
/** A reduction at the edges: sizes past a gigabyte, and filter names too long for the details' width. */
const WORST_FILTERED = { Shell: { ...FILTERED.Shell, filter: { stages: ["cargo", "a-filter-name-with-no-room-to-break-anywhere-at-all", ...Array.from({ length: 8 }, (_, index) => `stage${index}`)], unfiltered_utf8_bytes: 98_765_432_109, filtered_utf8_bytes: 1 } } }
const WORST_FILTERED_COMMAND = "cargo test --doc"
const ESTIMATED_COMMAND = "cat CHANGELOG.md"
const ESTIMATED_TOKENS = 2_134
const ESTIMATE = "~2.1k tokens"
const EXACT_ESTIMATE = "~2,134 tokens"
const ESTIMATED_ANNOTATION = "209 lines · ~2.1k tokens"
const ESTIMATED_HOLDS = "209 lines"
const SHORT_ESTIMATED_COMMAND = "true"
const SHORT_ESTIMATED_TOKENS = 9
const SHORT_ESTIMATE = "~9 tokens"
/** How far inside the toggle's edge a tap lands, beside the ⋮ next to it. */
const BESIDE_PX = 2
/** How much narrower than its own text a state word may measure and still show all of it. */
const SUBPIXEL = 0.5
/** How far apart the middles of two facts on one footer line may sit, for subpixel rounding. */
const LINE_SLACK_PX = 1
const MIN_TOUCH_TARGET = 44
const MARK_REM = 1.25
const EXITED_WORD = "Exit 1"
/** State words a phone line always shows whole. */
const SHORT_STATE_WORDS: ReadonlySet<string> = new Set([PROVENANCE_LABELS.abandoned, EXITED_WORD])
/** A line with room for a row's verb, target floor and the state word's first word, never for the whole word. */
const SQUEEZED_LINE = "14.5rem"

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
  await startSession(page, runtime.project)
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

/** Opens the ⋮ on `row`'s own line, and gives back the details it shows. */
async function openDetails(page: Page, row: Locator): Promise<Locator> {
  await row.locator(".tool-header").first().getByTestId("row-details").click()
  const panel = page.getByTestId("row-details-panel")
  await expect(panel).toBeVisible()
  return panel
}

async function stop(page: Page) {
  await page.getByTestId("stop").click()
}

async function footprint(row: Locator) {
  const box = await row.locator(".tool-toggle").first().evaluate((toggle) => {
    const rect = (selector: string) => toggle.querySelector(selector)!.getBoundingClientRect()
    const mark = rect(".tool-mark")
    const icon = rect(".tool-mark > .tool-icon")
    const badge = rect(".tool-mark > .tool-state")
    const verb = rect(".tool-verb")
    const line = toggle.getBoundingClientRect()
    return {
      size: mark.width / parseFloat(getComputedStyle(document.documentElement).fontSize),
      corner: badge.left > icon.left && badge.left < icon.right && badge.right > icon.right && badge.top > icon.top && badge.top < icon.bottom && badge.bottom > icon.bottom,
      inside: badge.right <= mark.right && badge.bottom <= mark.bottom && mark.bottom <= line.bottom && mark.right <= verb.left,
      offset: verb.left - line.left,
      height: line.height,
      touch: matchMedia("(pointer: coarse)").matches,
    }
  })
  expect(box.size).toBeCloseTo(MARK_REM)
  expect(box).toMatchObject({ corner: true, inside: true })
  if (box.touch) expect(box.height).toBeGreaterThanOrEqual(MIN_TOUCH_TARGET)
  return box.offset
}

test("an early call shows its chip, then reads as adopted, revised or abandoned, and a reload shows the same rows with the turn's cost", async ({ page }, info) => {
  await start(page)

  await heard(page, lines(1, FIRST_EARLY_START))
  const adopted = callRow(page, "cargo check")
  await expect(adopted.locator(".tool-chip")).toHaveText(PROVENANCE_LABELS.early)
  await expect(adopted.locator(".tool-chip")).toHaveAttribute("title", EARLY_NOTE)
  await expect(adopted).toHaveAttribute("data-status", "running")
  await expect(adopted.locator(".tool-state .tool-spinner")).toBeVisible()
  const running = await footprint(adopted)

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
  expect(await footprint(adopted)).toEqual(running)
  await expect((await opened(adopted)).getByTestId("tool-provenance")).toHaveCount(0)
  await expect(await openDetails(page, adopted)).toContainText(STARTED_LABELS.adopted)
  await page.keyboard.press("Escape")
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
  const footer = page.getByTestId("turn-usage").filter({ has: page.getByLabel(`${TURN_DETAILS} · ${REPLAYED_DURATION}`) })
  const count = footer.getByTestId("turn-facts")
  await expect(count).toHaveText("")
  if (info.project.use.hasTouch === true) expect(await touchReach(count)).toEqual({ width: true, height: true, pressable: true })
  const billed = page.getByTestId("turn-facts-details")
  await count.click()
  await expect(billed).toContainText(`${TURN_DETAILS} · ${REPLAYED_DURATION}`)
  await expect(billed.locator("dt")).toHaveText([TURN_LABELS.model, TURN_LABELS.input, TURN_LABELS.cacheRead, TURN_LABELS.cacheWrite, TURN_LABELS.output, TURN_LABELS.cost])
  await expect(billed.locator("dd").nth(1)).toHaveText(REPLAYED_INPUT)
  await expect(billed.locator("dd").last()).toHaveText(REPLAYED_COST)
  await count.click()
  await expect(billed).toHaveCount(0)
  await count.click()
  await expect(billed).toBeVisible()
  await page.keyboard.press("Escape")
  await expect(billed).toHaveCount(0)
  if (info.project.use.hasTouch !== true) {
    await count.focus()
    await page.keyboard.press("Enter")
    await expect(billed).toBeVisible()
    await page.keyboard.press("Escape")
    await expect(billed).toHaveCount(0)
  }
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

/** Whether a count's touch target, drawn by its `::after`, reaches a full
 * touch target each way, and a press that far from its middle lands on it. */
function touchReach(count: Locator): Promise<{ width: boolean; height: boolean; pressable: boolean }> {
  return count.evaluate((node, target) => {
    const reach = getComputedStyle(node, "::after")
    const box = node.getBoundingClientRect()
    const [x, y, half] = [box.left + box.width / 2, box.top + box.height / 2, target / 2 - 1]
    const presses = [[x, y - half], [x, y + half], [x - half, y], [x + half, y]]
    return {
      width: parseFloat(reach.width) >= target,
      height: parseFloat(reach.height) >= target,
      pressable: presses.every(([pressX, pressY]) => node.contains(document.elementFromPoint(pressX, pressY))),
    }
  }, MIN_TOUCH_TARGET)
}

/** Whether a control takes a full touch target each way. */
async function fingerWide(control: Locator): Promise<boolean> {
  const box = (await control.boundingBox())!
  return box.width >= MIN_TOUCH_TARGET && box.height >= MIN_TOUCH_TARGET
}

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

/** Measures a row's line, `width` wide if given, plus whatever its ⋮ and its clock take of the line. A part's own
 * width is measured on a copy free to take it, since an ellipsis can cut less than a pixel that
 * `scrollWidth` rounds away. */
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
    const details = header.querySelector<HTMLElement>(":scope > .row-details")
    const style = details && getComputedStyle(details)
    const detailsWidth = details && style && style.position !== "absolute" ? details.offsetWidth + parseFloat(style.marginInlineStart) : 0
    const clockWidth = header.querySelector<HTMLElement>(":scope > .tool-clock")?.offsetWidth ?? 0
    header.style.width = width && `calc(${width} + ${detailsWidth + clockWidth}px)`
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
  await footprint(row)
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
  await expect(adopted.getByTestId("tool-provenance")).toHaveCount(0)
  await expect(await openDetails(page, adopted)).toContainText(STARTED_LABELS.adopted)
  await shoot("03-adopted-open", adopted)
  await page.keyboard.press("Escape")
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
  await expect(mixed.getByTestId("tool-card")).toHaveCount(2)
  await expect(mixed.locator(".tool-target", { hasText: "cargo build" })).toHaveCount(0)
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

  const filtered = "shots-filtered"
  await heard(page, [
    reply("shots-filtered", "A run the server filtered for the model."),
    said(filtered, null, { stage: "drafting" }, FILTERED_COMMAND),
    said(filtered, "in_progress", { stage: null }),
    said(filtered, "completed", { durationMs: 8100, output: FILTERED }),
  ])
  const filteredRow = await opened(callRow(page, FILTERED_COMMAND))
  if (info.project.use.hasTouch === true) expect(await touchReach(filteredRow.getByTestId("shell-reduction"))).toEqual({ width: true, height: true, pressable: true })
  const reductionDetails = page.getByTestId("shell-reduction-details")
  await filteredRow.getByTestId("shell-reduction").click()
  await expect(reductionDetails).toBeVisible()
  await shoot("11b-filtered-shell", filteredRow)
  await page.keyboard.press("Escape")
  await expect(reductionDetails).toHaveCount(0)

  const worst = "shots-filtered-worst"
  await heard(page, [
    said(worst, null, { stage: "drafting" }, WORST_FILTERED_COMMAND),
    said(worst, "in_progress", { stage: null }),
    said(worst, "completed", { durationMs: 8100, output: WORST_FILTERED }),
  ])
  const worstRow = await opened(callRow(page, WORST_FILTERED_COMMAND))
  await worstRow.getByTestId("shell-reduction").click()
  await expect(reductionDetails).toBeVisible()
  const [details, screen] = [(await reductionDetails.boundingBox())!, page.viewportSize()!]
  expect(details.x).toBeGreaterThanOrEqual(0)
  expect(details.x + details.width).toBeLessThanOrEqual(screen.width)
  expect(await reductionDetails.evaluate((element) => element.scrollWidth <= element.clientWidth)).toBe(true)
  await shoot("11c-filtered-shell-worst", worstRow)
  await page.keyboard.press("Escape")
  await expect(reductionDetails).toHaveCount(0)

  const sized = "shots-estimate"
  await heard(page, [
    said(sized, null, { stage: "drafting" }, ESTIMATED_COMMAND),
    said(sized, "in_progress", { stage: null }),
    said(sized, "completed", { durationMs: 900, annotation: ESTIMATED_ANNOTATION, resultTokens: ESTIMATED_TOKENS }),
  ])
  const sizedRow = callRow(page, ESTIMATED_COMMAND)
  const sizedLine = sizedRow.locator(".tool-header").first()
  const sizedDetails = sizedLine.getByTestId("row-details")
  await expect(sizedRow.locator(".tool-annotation")).toHaveText(ESTIMATED_HOLDS)
  await expect(sizedLine).not.toContainText(ESTIMATE)
  if (info.project.use.hasTouch === true) expect(await fingerWide(sizedDetails)).toBe(true)
  const estimateDetails = await openDetails(page, sizedRow)
  await expect(estimateDetails).toContainText(RESULT_TOKENS)
  await expect(estimateDetails.locator("dd")).toContainText([EXACT_ESTIMATE])
  await shoot("16-result-estimate", sizedRow)
  await sizedDetails.click()
  await expect(estimateDetails).toHaveCount(0)
  if (info.project.use.hasTouch === true) {
    const short = "shots-short-estimate"
    await heard(page, [
      said(short, null, { stage: "drafting" }, SHORT_ESTIMATED_COMMAND),
      said(short, "in_progress", { stage: null }),
      said(short, "completed", { durationMs: 300, annotation: SHORT_ESTIMATE, resultTokens: SHORT_ESTIMATED_TOKENS }),
    ])
    const shortRow = callRow(page, SHORT_ESTIMATED_COMMAND)
    const shortDetails = shortRow.locator(".tool-header").first().getByTestId("row-details")
    const toggle = shortRow.locator(".tool-header > .tool-toggle")
    const expanded = (await toggle.getAttribute("aria-expanded"))!
    const [toggleBox, detailsBox] = [(await toggle.boundingBox())!, (await shortDetails.boundingBox())!]
    expect(toggleBox.x + toggleBox.width).toBeLessThanOrEqual(detailsBox.x + LINE_SLACK_PX)
    await page.touchscreen.tap(toggleBox.x + toggleBox.width - BESIDE_PX, detailsBox.y + detailsBox.height / 2)
    await expect(toggle).not.toHaveAttribute("aria-expanded", expanded)
    await expect(estimateDetails).toHaveCount(0)
    await shortDetails.tap()
    await expect(estimateDetails).toContainText(RESULT_TOKENS)
    await shoot("17-short-estimate", shortRow)
    await shortDetails.tap()
    await expect(estimateDetails).toHaveCount(0)
  }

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
  const footer = page.getByTestId("turn-usage").filter({ has: page.getByLabel(`${TURN_DETAILS} · ${REPLAYED_DURATION}`) })
  await expect(footer).toBeVisible()
  await shoot("14-reloaded-footer", footer)
  await footer.getByTestId("turn-facts").click()
  await expect(page.getByTestId("turn-facts-details")).toBeVisible()
  await shoot("15-billed-tokens", footer)
  await stop(page)
})

function shotPath(info: TestInfo, scheme: string, name: string) {
  return join(process.env.E2E_ARTIFACTS!, SHOTS, `${info.project.name}-${scheme}-${name}.png`)
}
