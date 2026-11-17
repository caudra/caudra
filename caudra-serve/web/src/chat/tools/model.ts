import type { AbandonReason, ToolOutput } from "@/acp/structured"
import { brief } from "@/chat/budget"
import { TODO_TOOL, todoTarget } from "@/chat/todos/model"
import { isOpen } from "@/chat/calls"
import type { CountFact } from "@/chat/count-details"
import { fallbackVerb, toolEntry, type Verbs } from "@/chat/tools/registry"
import { formatTokens } from "@/chat/turn/facts"
import type { Execution, OutcomeDetail, Provenance, ToolCallState } from "@/chat/types"

/** How much of the timeline a call takes: one line, a header and its body,
 * or a header over a bounded box that follows what it prints. */
export type Tier = "row" | "card" | "window"

/** The colour a row takes, which only failure, a finished call that went
 * wrong or found nothing, and a call waiting on the person get. */
export type Tone = "failed" | "warning" | "attention" | null

/** How a call the server counts as finished still went wrong: a command that
 * exited non-zero, was signalled or timed out, a tool that answered with an
 * error, or a change a remote host did not write. */
export type Problem = "exited" | "signalled" | "timedOut" | "toolError" | "notApplied"

/** What a problem is called on its own, and counted in a run's sentence. */
export const PROBLEM_LABELS: Record<Problem, { state: string; counted: string }> = {
  exited: { state: "Exited non-zero", counted: "exited non-zero" },
  signalled: { state: "Stopped by a signal", counted: "stopped by a signal" },
  timedOut: { state: "Timed out", counted: "timed out" },
  toolError: { state: "Returned an error", counted: "returned an error" },
  notApplied: { state: "Not applied", counted: "not applied" },
}

export type HeaderClock = { since: number } | { ms: number } | null

/** Everything a call's header says, in the order it says it. */
export interface HeaderParts {
  execution: Execution
  /** How a finished call still went wrong, which its state slot draws instead of a check. */
  problem: Problem | null
  /** The response left the call behind, which its state slot draws as a dash and never as a failure. */
  abandoned: boolean
  /** What the state slot says to someone who cannot see it. */
  state: string
  verb: string
  target: string
  literal: boolean
  /** Why it stands where it does: a stage, an outcome, an exit. */
  qualifier: string | null
  /** What the result holds, as its annotation says. */
  annotation: string | null
  /** About how many tokens the result adds to the context, where the server states it. */
  resultTokens: number | null
  chips: readonly "early"[]
  tone: Tone
  clock: HeaderClock
}

export const STATE_LABELS: Record<Execution, string> = {
  drafting: "Drafting",
  queued: "Queued",
  awaitingApproval: "Approval needed",
  running: "Running",
  cancelling: "Stopping",
  succeeded: "Done",
  failed: "Failed",
  cancelled: "Cancelled",
  unknown: "Status unavailable",
}

export const PROVENANCE_LABELS: Record<Exclude<Provenance, "ordinary">, string> = {
  early: "Early",
  adopted: "Adopted",
  abandoned: "Abandoned",
}

const OUTCOME_LABELS: Record<OutcomeDetail, string | null> = {
  denied: "Denied",
  timeout: "Timed out",
  invalidInput: "Invalid input",
  notFound: "Not found",
  empty: "Nothing found",
  other: null,
}

export const ABANDONED_FINISHED = "Finished, then abandoned"
export const ARGUMENTS_CHANGED = "Arguments changed"
export const EARLY_NOTE = "It started before the response finished."
const EARLY: HeaderParts["chips"] = ["early"]
const NO_CHIPS: HeaderParts["chips"] = []
export const RESULT_TOKENS = "Tokens this result adds to the context. Billed tokens are under the turn."
export const RESULT_TOKEN_LABELS = { estimate: "Estimate", billed: "Billed" }
export const RESULT_NOT_BILLED = "No, it only sizes the result"

function estimated(count: string, tokens: number): string {
  return `~${count} ${tokens === 1 ? "token" : "tokens"}`
}

/** A result's token estimate at a glance: `~340 tokens`, `~2.1k tokens`. */
export function estimateText(tokens: number): string {
  return estimated(formatTokens(tokens), tokens)
}

/** What a result's token estimate is, to the token, and that it is not what the turn billed. */
export function resultFacts(tokens: number): CountFact[] {
  return [
    { label: RESULT_TOKEN_LABELS.estimate, value: estimated(tokens.toLocaleString("en"), tokens) },
    { label: RESULT_TOKEN_LABELS.billed, value: RESULT_NOT_BILLED },
  ]
}

/** How `caudra-agent` joins what a result holds to the estimate it ends with. */
const ANNOTATION_SEPARATOR = " · "

/** An estimate as `caudra-agent` writes it: `~340 tokens`, `~2.1k tokens`, `~1 token`. */
const ESTIMATE_PART = /^~[\d.,]+[kmb]? tokens?$/

/** What a result holds, from an annotation that `caudra-agent` ends with the
 * estimate whenever it states one: the annotation without a last part that
 * is the estimate, or nothing where the estimate stands alone. */
export function resultHolds(annotation: string | null, resultTokens: number | null): string | null {
  if (annotation === null || resultTokens === null) return annotation
  const at = annotation.lastIndexOf(ANNOTATION_SEPARATOR)
  const last = at < 0 ? annotation : annotation.slice(at + ANNOTATION_SEPARATOR.length)
  if (!ESTIMATE_PART.test(last)) return annotation
  return at < 0 ? null : annotation.slice(0, at)
}

/** States worth a word beside the target; a running or settled call says it with its verb. */
const STATE_QUALIFIED: ReadonlySet<Execution> = new Set(["drafting", "queued", "awaitingApproval", "cancelling", "cancelled", "unknown"])
const CARD_OUTPUTS: ReadonlySet<string> = new Set(["Diff", "Patch", "WriteCode", "Image", "SavedImage", "HtmlRender"])
const REPORT_FAMILY = "report_to_parent"
/** What a search that found nothing answers with, as `caudra-agent` spells it. */
const NO_FILES_FOUND = "No files found"
/** The arguments that name what a call works on, which a replayed call, titled only by its tool, still carries. */
const TARGET_ARGUMENTS = ["symbol", "task", "filePath", "pattern", "query", "url", "path"] as const
const NAME_PARTS = /[_.\-\s]+/

function inputOf(rawInput: unknown): Record<string, unknown> | null {
  return typeof rawInput === "object" && rawInput !== null ? (rawInput as Record<string, unknown>) : null
}

/** The shell command a call runs, from its input. */
export function commandOf(rawInput: unknown): string | null {
  const input = inputOf(rawInput)
  return typeof input?.command === "string" ? input.command : null
}

function argumentTarget(rawInput: unknown): string | null {
  const input = inputOf(rawInput)
  const named = TARGET_ARGUMENTS.map((key) => input?.[key]).find((value) => typeof value === "string" && value !== "")
  return typeof named === "string" ? named : null
}

function settledOutput(call: ToolCallState): ToolOutput | null {
  const output = call.structured?.output
  return output === undefined || "deferred" in output ? null : output
}

/** A search that finished and found nothing, which the output alone can tell. */
export function foundNothing(output: ToolOutput | null): boolean {
  if (output === null) return false
  if ("GrepResult" in output) return output.GrepResult.capped === undefined && output.GrepResult.entries.every((entry) => entry.groups.every((group) => group.lines.every((line) => !line.is_match)))
  return "Plain" in output && output.Plain.text.trim() === NO_FILES_FOUND
}

/** The verb a call reads as where it stands: the server's verbs, else the
 * registry's, before a card hint's label, since a label is only as current as
 * the last update that carried it and this page marks calls cancelling or
 * unknown on its own. While the model writes the call, a label that names the
 * draft wins, and a finished call's past tense never shows. A change that did
 * not land reads in the plain tense: it was asked for, never done. */
export function verbFor(execution: Execution, toolName: string | null, verbs: Verbs | undefined, label?: string, landed = true): string {
  if (execution === "drafting") return label !== undefined && label !== verbs?.past ? label : (verbs?.present ?? fallbackVerb(toolName))
  if (verbs) {
    if (execution === "succeeded") return landed ? verbs.past : verbs.plain
    return execution === "running" || execution === "cancelling" ? verbs.present : verbs.plain
  }
  return landed ? (label ?? fallbackVerb(toolName)) : fallbackVerb(toolName)
}

function verbOf(call: ToolCallState, problem: Problem | null): string {
  const card = call.structured?.card
  return verbFor(call.execution, call.toolName, card?.verbs ?? toolEntry(card?.family, call.toolName).verbs, card?.label, problem !== "notApplied")
}

/** What the server's preview of the call names, which outlives a start that clears the title. */
function previewTarget(call: ToolCallState): string | null {
  const preview = call.structured?.preview
  return preview && !("deferred" in preview) ? preview.preview : null
}

/** The command a call runs, else what the model has written of it so far. */
export function shownCommand(call: Pick<ToolCallState, "rawInput" | "structured" | "toolName">): string | null {
  const command = commandOf(call.rawInput)
  if (command !== null) return command
  const { structured } = call
  const preview = structured?.preview
  if (!preview || "deferred" in preview || toolEntry(structured.card?.family, call.toolName).drafts !== "command") return null
  return preview.body
}

/** Whether `text` only names the tool, whole or by some of its words, as a
 * replay titles `guarded_mock` "mock". */
function namesTool(text: string, toolName: string | null): boolean {
  if (toolName === null || text === "") return false
  const toolWords = toolName.toLowerCase().split(NAME_PARTS)
  return text.toLowerCase().split(NAME_PARTS).every((word) => toolWords.includes(word))
}

/** What the call works on: its title after the verb, else what the server's
 * preview, the command, or its arguments named, when the title only names
 * the tool or repeats the verb. Only the title is checked for naming the
 * tool: an argument that reads like the tool's name is still its target. */
function targetOf(call: ToolCallState, verb: string): string {
  const { title, toolName } = call
  const titled = (title.startsWith(`${verb} `) ? title.slice(verb.length + 1) : title).trim()
  const named = titled === "" || title === verb || title === call.structured?.card?.label || namesTool(titled, toolName)
  return brief(named ? (previewTarget(call) ?? commandOf(call.rawInput) ?? argumentTarget(call.rawInput) ?? "").trim() : titled)
}

/** How a command that went wrong exited, as its header says it. */
export function exitLabel(output: ToolOutput | null): string | null {
  if (output === null || !("Shell" in output)) return null
  const shell = output.Shell
  if (shell.timed_out) return OUTCOME_LABELS.timeout
  if (shell.signal !== null) return `Signal ${shell.signal}`
  return shell.exit_code === null || shell.exit_code === 0 ? null : `Exit ${shell.exit_code}`
}

function qualifierOf(call: ToolCallState, output: ToolOutput | null, problem: Problem | null): string | null {
  if (call.execution === "failed") return (call.outcome && OUTCOME_LABELS[call.outcome]) ?? exitLabel(output) ?? STATE_LABELS.failed
  if (STATE_QUALIFIED.has(call.execution)) return STATE_LABELS[call.execution]
  return exitLabel(output) ?? (problem === null ? null : PROBLEM_LABELS[problem].state)
}

/** Whether the call failed, which a call the response left behind never counts as. */
export function isFailure(call: Pick<ToolCallState, "execution"> & Partial<Pick<ToolCallState, "provenance">>): boolean {
  return call.execution === "failed" && call.provenance !== "abandoned"
}

/** The problem a call the server counts as succeeded still had, from its output. */
export function problemOf(call: ToolCallState): Problem | null {
  return call.execution === "succeeded" ? outputProblem(settledOutput(call)) : null
}

/** The problem a finished call's output reports, which a call inside another one shows too. */
export function outputProblem(output: ToolOutput | null): Problem | null {
  if (output === null) return null
  if ("Patch" in output) return output.Patch.applied === false ? "notApplied" : null
  if ("Mcp" in output) return output.Mcp.is_error ? "toolError" : null
  if (!("Shell" in output)) return null
  const shell = output.Shell
  if (shell.timed_out) return "timedOut"
  if (shell.signal !== null) return "signalled"
  return shell.exit_code === null || shell.exit_code === 0 ? null : "exited"
}

function toneOf(call: ToolCallState, output: ToolOutput | null, problem: Problem | null): Tone {
  if (call.execution === "failed") return "failed"
  if (call.execution === "awaitingApproval") return "attention"
  if (call.execution !== "succeeded") return null
  return problem !== null || foundNothing(output) ? "warning" : null
}

function clockOf(call: ToolCallState): HeaderClock {
  if ((call.execution === "running" || call.execution === "cancelling") && call.startedAt !== undefined) return { since: call.startedAt }
  return !isOpen(call.execution) && call.durationMs !== undefined ? { ms: call.durationMs } : null
}

/** Why a run was left behind, and whether it ran to its end, or null where that is not known. */
export interface LeftBehind {
  reason: AbandonReason
  finished: boolean | null
}

/** How a call came to run, top-level or inside a batch. */
export interface Marked {
  execution: Execution
  provenance?: Provenance
  revised?: boolean
  abandoned?: LeftBehind
}

/** How the call was left behind, as far as is true. A turn that ends, by
 * stop or by error, leaves its early runs behind once they have a result,
 * and a cancelled run has one, so the server says it finished and that the
 * response started over. It did neither, and the reason is not known. */
export function leftBehind({ execution, abandoned }: Pick<Marked, "execution" | "abandoned">): LeftBehind | undefined {
  if (abandoned?.finished !== true || execution !== "cancelled") return abandoned
  return { reason: abandoned.reason === "stream_reset" ? "other" : abandoned.reason, finished: false }
}

/** What how a call came to run adds to its header: an early call carries a
 * quiet chip, an adopted one reads as any call, one the response left
 * behind reads as abandoned, never as failed, and says whether it had
 * finished, and one whose arguments the response changed says so. */
export function provenanceParts(parts: HeaderParts, marked: Marked): HeaderParts {
  const { provenance, revised } = marked
  if (provenance === "abandoned") {
    const said = leftBehind(marked)?.finished ? ABANDONED_FINISHED : PROVENANCE_LABELS.abandoned
    return { ...parts, abandoned: true, problem: null, state: said, qualifier: said, tone: null, chips: NO_CHIPS }
  }
  return { ...parts, chips: provenance === "early" ? EARLY : NO_CHIPS, qualifier: revised ? ARGUMENTS_CHANGED : parts.qualifier }
}

export function headerOf(call: ToolCallState): HeaderParts {
  const output = settledOutput(call)
  const problem = problemOf(call)
  const verb = verbOf(call, problem)
  const resultTokens = call.structured?.resultTokens ?? null
  const parts: HeaderParts = {
    execution: call.execution,
    problem,
    abandoned: false,
    state: problem === null ? STATE_LABELS[call.execution] : PROBLEM_LABELS[problem].state,
    verb,
    target: call.toolName === TODO_TOOL ? todoTarget(call) : targetOf(call, verb),
    literal: !!toolEntry(call.structured?.card?.family, call.toolName).literal,
    qualifier: qualifierOf(call, output, problem),
    annotation: resultHolds(call.structured?.annotation || null, resultTokens),
    resultTokens,
    chips: NO_CHIPS,
    tone: toneOf(call, output, problem),
    clock: clockOf(call),
  }
  return provenanceParts(parts, call)
}

/** The tier a call takes: a running call the server draws in a window
 * follows there; failures, calls whose arguments changed after they
 * started, writes, diffs, images and reports show their body, unless the
 * server keeps the call to a row; everything else is a line that opens on
 * request. The reader's own choice, held by the row, outranks all of it. */
export function tierOf(call: ToolCallState): Tier {
  const card = call.structured?.card
  if (card?.window && isOpen(call.execution)) return "window"
  if (isFailure(call) || call.revised) return "card"
  if (card?.collapsed) return "row"
  if (card?.write || card?.family === REPORT_FAMILY || call.structured?.documents?.length) return "card"
  const output = settledOutput(call)
  return output !== null && CARD_OUTPUTS.has(Object.keys(output)[0]) ? "card" : "row"
}

/** The frame a call of `tier` draws `depth` levels under the timeline: only
 * a call on the timeline itself draws a card or a window as a box; deeper,
 * it is a row whose open body shows on a tint. The tier still decides what
 * the call shows and whether it follows its output. */
export function frameOf(tier: Tier, depth: number): Tier {
  return depth === 0 ? tier : "row"
}

/** Whether the call's row takes the larger of the list's size classes from
 * the start: a write shows its body, and a windowed call its tail. */
export function opensWide(call: ToolCallState): boolean {
  const card = call.structured?.card
  return !!(card?.write || card?.window)
}
