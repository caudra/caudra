import type { ToolOutput } from "@/acp/structured"
import { brief } from "@/chat/budget"
import { isOpen } from "@/chat/calls"
import { fallbackVerb, toolEntry, type Verbs } from "@/chat/tools/registry"
import type { Execution, OutcomeDetail, Provenance, ToolCallState } from "@/chat/types"

/** How much of the timeline a call takes: one line, a header and its body,
 * or a header over a bounded box that follows what it prints. */
export type Tier = "row" | "card" | "window"

/** The colour a row takes, which only failure, a finished call that went
 * wrong or found nothing, and a call waiting on the person get. */
export type Tone = "failed" | "warning" | "attention" | null

/** How a call the server counts as finished still went wrong: a command that
 * exited non-zero, was signalled or timed out, or a tool that answered with an error. */
export type Problem = "exited" | "signalled" | "timedOut" | "toolError"

/** What a problem is called on its own, and counted in a run's sentence. */
export const PROBLEM_LABELS: Record<Problem, { state: string; counted: string }> = {
  exited: { state: "Exited non-zero", counted: "exited non-zero" },
  signalled: { state: "Stopped by a signal", counted: "stopped by a signal" },
  timedOut: { state: "Timed out", counted: "timed out" },
  toolError: { state: "Returned an error", counted: "returned an error" },
}

export type HeaderClock = { since: number } | { ms: number } | null

/** Everything a call's header says, in the order it says it. */
export interface HeaderParts {
  execution: Execution
  /** How a finished call still went wrong, which its state slot draws instead of a check. */
  problem: Problem | null
  /** What the state slot says to someone who cannot see it. */
  state: string
  verb: string
  target: string
  literal: boolean
  /** Why it stands where it does: a stage, an outcome, an exit. */
  qualifier: string | null
  annotation: string | null
  chips: readonly Exclude<Provenance, "ordinary">[]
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

export const CHIP_LABELS: Record<Exclude<Provenance, "ordinary">, string> = {
  early: "Early",
  adopted: "Adopted",
  abandoned: "Abandoned",
}

const OUTCOME_LABELS: Record<OutcomeDetail, string | null> = {
  denied: "Denied",
  timeout: "Timed out",
  invalidInput: "Invalid input",
  notFound: "Not found",
  revised: "Revised arguments",
  empty: "Nothing found",
  other: null,
}

/** States worth a word beside the target; a running or settled call says it with its verb. */
const STATE_QUALIFIED: ReadonlySet<Execution> = new Set(["drafting", "queued", "awaitingApproval", "cancelling", "cancelled", "unknown"])
const CARD_OUTPUTS: ReadonlySet<string> = new Set(["Diff", "Patch", "WriteCode", "Image", "SavedImage", "HtmlRender"])
const REPORT_FAMILY = "report_to_parent"
/** What a search that found nothing answers with, as `caudra-agent` spells it. */
const NO_FILES_FOUND = "No files found"

/** The shell command a call runs, from its input. */
export function commandOf(rawInput: unknown): string | null {
  const input = typeof rawInput === "object" && rawInput !== null ? (rawInput as Record<string, unknown>) : null
  return typeof input?.command === "string" ? input.command : null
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
 * draft wins, and a finished call's past tense never shows. */
export function verbFor(execution: Execution, toolName: string | null, verbs: Verbs | undefined, label?: string): string {
  if (execution === "drafting") return label !== undefined && label !== verbs?.past ? label : (verbs?.present ?? fallbackVerb(toolName))
  if (verbs) {
    if (execution === "succeeded") return verbs.past
    return execution === "running" || execution === "cancelling" ? verbs.present : verbs.plain
  }
  return label ?? fallbackVerb(toolName)
}

function verbOf(call: ToolCallState): string {
  const card = call.structured?.card
  return verbFor(call.execution, call.toolName, card?.verbs ?? toolEntry(card?.family, call.toolName).verbs, card?.label)
}

/** What the call works on: its title, or the command when the title only
 * names the tool or repeats the verb. */
function targetOf(call: ToolCallState, verb: string): string {
  const { title, toolName } = call
  const named = title === "" || title === toolName || title === call.structured?.card?.label || title === verb
  const text = named ? (commandOf(call.rawInput) ?? "") : title.startsWith(`${verb} `) ? title.slice(verb.length + 1) : title
  return brief(text.trim())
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

/** The problem a call the server counts as succeeded still had, from its output. */
export function problemOf(call: ToolCallState): Problem | null {
  return call.execution === "succeeded" ? outputProblem(settledOutput(call)) : null
}

/** The problem a finished call's output reports, which a call inside another one shows too. */
export function outputProblem(output: ToolOutput | null): Problem | null {
  if (output === null) return null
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

export function headerOf(call: ToolCallState): HeaderParts {
  const output = settledOutput(call)
  const verb = verbOf(call)
  const problem = problemOf(call)
  return {
    execution: call.execution,
    problem,
    state: problem === null ? STATE_LABELS[call.execution] : PROBLEM_LABELS[problem].state,
    verb,
    target: targetOf(call, verb),
    literal: !!toolEntry(call.structured?.card?.family, call.toolName).literal,
    qualifier: qualifierOf(call, output, problem),
    annotation: call.structured?.annotation || null,
    chips: call.provenance === "ordinary" ? [] : [call.provenance],
    tone: toneOf(call, output, problem),
    clock: clockOf(call),
  }
}

/** The tier a call takes: a running call the server draws in a window
 * follows there; failures, writes, diffs, images and reports show their
 * body, unless the server keeps the call to a row; everything else is a
 * line that opens on request. The reader's own choice, held by the row,
 * outranks all of it. */
export function tierOf(call: ToolCallState): Tier {
  const card = call.structured?.card
  if (card?.window && isOpen(call.execution)) return "window"
  if (call.execution === "failed") return "card"
  if (card?.collapsed) return "row"
  if (card?.write || card?.family === REPORT_FAMILY || call.structured?.documents?.length) return "card"
  const output = settledOutput(call)
  return output !== null && CARD_OUTPUTS.has(Object.keys(output)[0]) ? "card" : "row"
}

/** Whether the call's row takes the larger of the list's size classes from
 * the start: a write shows its body, and a windowed call its tail. */
export function opensWide(call: ToolCallState): boolean {
  const card = call.structured?.card
  return !!(card?.write || card?.window)
}
