import type { ToolOutput } from "@/acp/structured"
import type { TaskReport } from "@/acp/tasks"
import { rowElapsed } from "@/chat/clock"
import { liveCallOutput } from "@/chat/task-output"
import { BOXED_CLOCK, copyValue, exitLabel, STATE_LABELS, type HeaderParts } from "@/chat/tools/model"
import type { OutputOf } from "@/chat/tools/output"
import { toolEntry } from "@/chat/tools/registry"
import { contentText } from "@/chat/tools/text"
import type { ChatItem, ChatSession, Execution, ToolCallState, Transcript } from "@/chat/types"

/** How many lines an output box grows to: on a screen with a fine pointer,
 * under a finger, and under a batch or snippet that ran the command. */
export const BOX_LINES = 12
export const COARSE_BOX_LINES = 8
export const NESTED_BOX_LINES = 6
/** The line an empty box keeps for saying so. */
const MIN_BOX_LINES = 1
export const NO_OUTPUT_YET = "No output yet."
export const NO_OUTPUT = "No output."
export const STATUS_SEPARATOR = " · "
export const RAW_OUTPUT = "Raw output"
export const SHOW_FULL_OUTPUT = "Show full output"
export const PAUSED = "Paused"
export const RESUME = "Resume"
export const LIVE_OUTPUT = "Live output"
export const COMMAND_OUTPUT = "Command output"
/** A result this long draws only the lines around those in view: a chunk of
 * them, those that fit, and some over either side for a scroll to land in. */
export const WINDOWED_FROM_LINES = 400
export const WINDOW_CHUNK_LINES = 100
export const OVERSCAN_LINES = 50
/** How many lines a box that fills its view is taken to fit before it scrolled. */
const FILL_FIT_LINES = 80
/** Where a box's tab stops fall, as a browser draws `pre` text. */
const TAB_COLUMNS = 8
const TAB = "\t"
const SECOND_MS = 1000
const MINUTE_S = 60
const HOUR_S = 3600
const CLOCK_DIGITS = 2
const ESCAPE = "\u001b"
const CONTROL_SEQUENCE = "\u009b"
/** What a terminal acts on rather than shows, in ECMA-48's forms: control
 * sequences (`ESC [`, or the one-byte CSI), operating system commands ended
 * by BEL or ST (`ESC \`, or the one-byte ST), the other strings ended by ST
 * (`ESC P`, `X`, `^`, `_`), escapes with intermediates such as charset
 * designation (`ESC ( B`), and an escape with one final character. */
const ESCAPE_SEQUENCES = /\u001b(?:\[[0-?]*[ -/]*[@-~]|\][^\u0007\u001b\u009c]*(?:\u0007|\u001b\\|\u009c)?|[PX^_][^\u001b\u009c]*(?:\u001b\\|\u009c)?|[ -/]+[0-~]|[0-~])|\u009b[0-?]*[ -/]*[@-~]/g
/** Where a command started, it prints; before that it waits to be written or approved. */
const PRINTING: ReadonlySet<Execution> = new Set(["running", "cancelling"])
/** How the server frames what the model reads of a command, which a reader is
 * shown without: the status line caudra-workcell's `shell_status` ends it
 * with, then what Workcell's `model_text` or `filtered_rendering` wrote:
 * either what it says in place of no output, both streams under their
 * headings, or what the filter left with its notice, the stderr heading where
 * stderr stayed. Text without the status line is not framed. */
const LATER_STATUSES = String.raw`output limit exceeded|exit code -?\d+|signal \d+|exit unknown|took [^;\]\n]+`
const STATUS_LINE = new RegExp(String.raw`\n\n\[shell status: (?:timed out after [^;\]\n]+|${LATER_STATUSES})(?:; (?:${LATER_STATUSES}))*\]$`)
const NO_OUTPUT_SAID = /^Command exited with code (?:-?\d+|unknown) and produced no output\.(?:\n\[\d+ progress redraws collapsed\])?$/
const REDRAWS_NOTE = /\n\[\d+ progress redraws collapsed\]$/
const FILTER_NOTICE = /\n\[filtered: [\w.-]+(?:, [\w.-]+)*\]$/
const STDOUT_HEADING = "stdout tail:\n"
const STDERR_HEADING = "stderr tail:\n"
const EDGE_NEWLINES = /^\n+|\n+$/g

type ShellResult = OutputOf<"Shell">
type Entities = Transcript["entities"]

/** The most lines a box shows, `nested` under a call that ran it, `coarse` under a finger. */
export function boxCap(nested: boolean, coarse: boolean): number {
  if (nested) return NESTED_BOX_LINES
  return coarse ? COARSE_BOX_LINES : BOX_LINES
}

/** How many lines a box that showed `shown` shows once its text holds `lines`:
 * it grows a whole line at a time up to `cap` and never gets shorter. */
export function grownLines(shown: number, cap: number, lines: number): number {
  return Math.max(shown, Math.min(cap, Math.max(lines, MIN_BOX_LINES)))
}

/** `text` as a box draws it: without what a terminal would act on, and without the newline that ends its last line. */
export function boxText(text: string): string {
  const shown = text.includes(ESCAPE) || text.includes(CONTROL_SEQUENCE) ? text.replace(ESCAPE_SEQUENCES, "") : text
  return shown.endsWith("\n") ? shown.slice(0, -1) : shown
}

export function lineCount(text: string): number {
  if (text === "") return 0
  let lines = 1
  for (let at = text.indexOf("\n"); at !== -1; at = text.indexOf("\n", at + 1)) lines++
  return lines
}

/** Where a box's reader is in its lines: the first line in view, and how many fit. */
export interface LinesInView {
  first: number
  fit: number
}

export function sameChunk(a: LinesInView, b: LinesInView): boolean {
  return a.fit === b.fit && Math.floor(a.first / WINDOW_CHUNK_LINES) === Math.floor(b.first / WINDOW_CHUNK_LINES)
}

/** The lines `[start, end)` of `total` a box draws where it ended with more
 * than it draws in full, around those `view` says the reader sees, else at its
 * end; null where it draws them all. The band moves a chunk at a time, so
 * scrolling within one draws nothing new. */
export function lineBand(total: number, ended: boolean, view: LinesInView | null, cap: number | null): { start: number; end: number } | null {
  if (!ended || total < WINDOWED_FROM_LINES) return null
  const fit = view?.fit ?? cap ?? FILL_FIT_LINES
  const first = view?.first ?? Math.max(0, total - fit)
  const chunk = Math.floor(first / WINDOW_CHUNK_LINES) * WINDOW_CHUNK_LINES
  return { start: Math.max(0, chunk - OVERSCAN_LINES), end: Math.min(total, chunk + WINDOW_CHUNK_LINES + fit + OVERSCAN_LINES) }
}

/** How many columns the widest of `lines` takes, a tab to its full stop. */
export function widestLine(lines: readonly string[]): number {
  let widest = 0
  for (const line of lines) widest = Math.max(widest, line.includes(TAB) ? tabbedColumns(line) : line.length)
  return widest
}

function tabbedColumns(line: string): number {
  let columns = 0
  for (const character of line) columns = character === TAB ? (Math.floor(columns / TAB_COLUMNS) + 1) * TAB_COLUMNS : columns + 1
  return columns
}

/** The room for the lines `[from, to)` a box does not draw, in pieces that
 * end where a chunk ends, so a scroll that jumps past the lines it draws stops
 * at the start of a chunk, as it would stop at a line, never back at the lines
 * it draws. */
export function roomPieces(from: number, to: number): { at: number; lines: number }[] {
  const pieces = []
  for (let at = from; at < to; ) {
    const end = Math.min(to, (Math.floor(at / WINDOW_CHUNK_LINES) + 1) * WINDOW_CHUNK_LINES)
    pieces.push({ at, lines: end - at })
    at = end
  }
  return pieces
}

/** What a box that holds `held` lines and shows the last `shown` of them says
 * of the lines before those: all the command printed before them where
 * `printed` says how many lines it printed in all, else those the box holds
 * above them; null where there are none. */
export function aboveText(held: number, shown: number, printed: number | undefined): string | null {
  const above = Math.max(held, printed ?? 0) - Math.min(held, shown)
  if (above <= 0) return null
  const lines = above === 1 ? "line" : "lines"
  return printed === undefined ? `↑ ${above} ${lines} above` : `↑ ${above} earlier ${lines}`
}

/** A running command's clock: `0:07`, `12:30`, `1:02:03`. */
export function formatClock(ms: number): string {
  const whole = Math.max(0, Math.floor(ms / SECOND_MS))
  const seconds = String(whole % MINUTE_S).padStart(CLOCK_DIGITS, "0")
  const minutes = Math.floor(whole / MINUTE_S) % MINUTE_S
  if (whole < HOUR_S) return `${minutes}:${seconds}`
  return `${Math.floor(whole / HOUR_S)}:${String(minutes).padStart(CLOCK_DIGITS, "0")}:${seconds}`
}

/** Whether a call runs a shell command, whose output shows in a box. */
export function boxesOutput(call: Pick<ToolCallState, "structured" | "toolName">): boolean {
  return toolEntry(call.structured?.card?.family, call.toolName).drafts === "command"
}

/** Whether a call in `execution` started and prints. */
export function printing(execution: Execution): boolean {
  return PRINTING.has(execution)
}

/** What the model read of a command, as a reader reads it: without the server's
 * framing where `modelText` is framed as the server frames it, else as it is.
 * `stderr` says whether the command wrote to stderr, where that is known, so a
 * filtered result without it keeps a line that reads like the stderr heading. */
export function readerText(modelText: string, stderr = true): string {
  return framedText(modelText, stderr)?.replace(EDGE_NEWLINES, "") ?? modelText
}

function framedText(modelText: string, stderr: boolean): string | null {
  const status = STATUS_LINE.exec(modelText)
  if (status === null) return null
  const body = modelText.slice(0, status.index)
  if (NO_OUTPUT_SAID.test(body)) return ""
  if (body.startsWith(STDOUT_HEADING)) {
    const printed = splitStreams(body.slice(STDOUT_HEADING.length).replace(REDRAWS_NOTE, ""))
    if (printed !== null) return printed
  }
  const notice = FILTER_NOTICE.exec(body)
  if (notice === null || notice.index === 0) return null
  const rendered = body.slice(0, notice.index)
  return (stderr ? (splitStreams(rendered) ?? leadingStderr(rendered)) : null) ?? rendered
}

/** Both streams of `text`, where stderr follows stdout under its heading, else null. */
function splitStreams(text: string): string | null {
  const heading = text.lastIndexOf(`\n${STDERR_HEADING}`)
  return heading === -1 ? null : joined(text.slice(0, heading), text.slice(heading + 1 + STDERR_HEADING.length))
}

/** Stderr alone where `text` is all of it under its heading, else null. */
function leadingStderr(text: string): string | null {
  return text.startsWith(STDERR_HEADING) ? text.slice(STDERR_HEADING.length) : null
}

/** What a command printed, `stdout` then `stderr`. */
function joined(stdout: string, stderr: string): string {
  return stdout === "" || stdout.endsWith("\n") ? `${stdout}${stderr}` : `${stdout}\n${stderr}`
}

/** What a command printed, as a box shows it once it ended: what the server
 * filtered it to where it did, else all it printed. */
export function shellResultText(shell: ShellResult): string {
  return shell.filter === null ? joined(shell.stdout, shell.stderr) : readerText(shell.model_text, shell.stderr !== "")
}

/** All a command printed, where its box shows less by default, else null. */
export function shellRawText(shell: ShellResult): string | null {
  return shell.filter === null ? null : joined(shell.stdout, shell.stderr)
}

/** How a command ended, in a word or two: its exit, else how its call ended. */
export function commandEnding(output: ToolOutput | null, execution: Execution): string {
  const shell = output !== null && "Shell" in output ? output.Shell : null
  if (shell !== null && shell.exit_code !== null && exitLabel(output) === null) return `Exit ${shell.exit_code}`
  return exitLabel(output) ?? STATE_LABELS[execution]
}

/** What a call's header says while its output box shows: the box's status
 * line tells its time and how it ended, so the header holds its clock's
 * column blank, at the same width whether it runs, ended or failed, and
 * leaves the ending out. */
export function boxedHeader(parts: HeaderParts): HeaderParts {
  return { ...parts, clock: parts.clock === null ? null : BOXED_CLOCK, qualifier: null }
}

/** How a box's command ended, as its call's header would say it, else by its exit or state. */
export function boxEnding(qualifier: string | null, output: ToolOutput | null, execution: Execution): string {
  return qualifier ?? commandEnding(output, execution)
}

/** `ending`, then how long it took where that is known. */
export function endingText(ending: string, duration: string | null): string {
  return duration === null ? ending : `${ending}${STATUS_SEPARATOR}${duration}`
}

/** How long a command that ended took, as its result says, else as its call does, where either
 * says it took a second or more. */
export function ranFor(output: ToolOutput | null, durationMs: number | undefined): string | null {
  const ms = (output !== null && "Shell" in output ? output.Shell.duration_ms : null) ?? durationMs
  return ms === undefined ? null : rowElapsed(ms)
}

/** What the call's box shows while it runs: the tail the server sends, else what its updates hold. */
export function printedText(call: ToolCallState): string {
  return call.tail ?? contentText(call.content) ?? ""
}

/** What the call's box shows once it ended: its result, else what its last
 * update or its raw output says, and only where neither does, the last it printed. */
export function endedText(call: ToolCallState, output: ToolOutput | null): string {
  if (output !== null && "Shell" in output) return shellResultText(output.Shell)
  const said = contentText(call.content)
  if (said) return readerText(said)
  return copyValue(call.rawOutput) || (call.tail ?? "")
}

/** What a call a batch or snippet ran shows once it ended: its result, else its error, else the last it printed. */
export function nestedEndedText(output: ToolOutput | null, error: string | undefined, printed: string): string {
  return output !== null && "Shell" in output ? shellResultText(output.Shell) : (error ?? printed)
}

/** All a call printed where its ended box shows less by default, else null. */
export function endedRawText(output: ToolOutput | null): string | null {
  return output !== null && "Shell" in output ? shellRawText(output.Shell) : null
}

/** What the call `id`, which a batch or snippet in `transcript` ran, printed so far. */
export function nestedPrinted(transcript: Transcript, runnerKey: string, id: string): Printed {
  const runner = transcript.entities[runnerKey]
  if (runner?.type !== "tool") return NOTHING_PRINTED
  return { text: runner.call.childTails?.[id] ?? "", lines: runner.call.childLines?.[id] }
}

/** What a running command printed so far as its box shows it, and how many lines it printed in all where the server said. */
export interface Printed {
  text: string
  lines: number | undefined
}

export const NOTHING_PRINTED: Printed = { text: "", lines: undefined }

export function samePrinted(a: Printed, b: Printed): boolean {
  return a.text === b.text && a.lines === b.lines
}

/** What the transcript holds of call `key` as its box shows it while it runs. */
export function printedOf(transcript: Transcript, key: string): Printed {
  const item = transcript.entities[key]
  return item?.type === "tool" ? { text: printedText(item.call), lines: item.call.printedLines } : NOTHING_PRINTED
}

/** A command its call moved to the background or started there, as its box shows it. */
export interface BackgroundRun {
  taskId: string
  running: boolean
  text: string
  /** How many lines it printed in all while it runs, where the server said. */
  lines: number | undefined
  report: TaskReport | null
}

const callTasks = new WeakMap<Entities, Map<string, string>>()

/** The background task each call in `entities` started, by the call's id, worked out once for each `entities`. */
function tasksByCall(entities: Entities): Map<string, string> {
  let tasks = callTasks.get(entities)
  if (tasks !== undefined) return tasks
  tasks = new Map()
  for (const item of Object.values<ChatItem>(entities)) {
    if (item.type === "task" && item.task.toolCallId !== undefined) tasks.set(item.task.toolCallId, item.task.taskId)
  }
  callTasks.set(entities, tasks)
  return tasks
}

/** The background task the call `callId` of the conversation `lane` (the
 * session's own when null) runs as or ran as, where `session` knows of it: by
 * what it prints while it runs, else by the report that names its call. */
export function backgroundRun(session: ChatSession | undefined, callId: string, lane: string | null): BackgroundRun | null {
  if (session === undefined) return null
  const live = liveCallOutput(session, callId, lane ?? undefined)
  const entities = lane === null ? session.entities : session.childConversations[lane]?.shown.entities
  const taskId = live?.taskId ?? (entities === undefined ? undefined : tasksByCall(entities).get(callId))
  if (taskId === undefined) return null
  const task = entities?.[`task:${taskId}`]
  const report = task?.type === "task" ? task.task : null
  return { taskId, running: live !== null, text: live?.output.tail ?? readerText(report?.output ?? ""), lines: live?.output.lines, report }
}

/** The same background run where what a box draws of it is the same. */
export function sameRun(a: BackgroundRun | null, b: BackgroundRun | null): boolean {
  return a === b || (a !== null && b !== null && a.taskId === b.taskId && a.running === b.running && a.text === b.text && a.lines === b.lines && a.report === b.report)
}
