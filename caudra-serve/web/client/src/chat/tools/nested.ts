import { z } from "zod"

import { toolOutputSchema, type BatchEntry, type CodeCall, type DeferredOutput, type ToolOutput } from "@/acp/structured"
import { brief } from "@/chat/budget"
import { childCallId, childPath } from "@/chat/child-calls"
import { answerSummary, decisionAnswer, type DecisionAnswer } from "@/chat/tools/decision-answers"
import { clockOf, exitLabel, foundNothing, isFailure, outputProblem, PROBLEM_LABELS, provenanceParts, STATE_LABELS, verbFor, type HeaderParts, type LeftBehind, type Tone } from "@/chat/tools/model"
import { kindOf, type OutputKind, type OutputOf } from "@/chat/tools/output"
import { toolEntry } from "@/chat/tools/registry"
import type { Decision, Execution, Provenance, ToolCallState, ToolItem } from "@/chat/types"
import { isBySpace, type SpaceRefusal } from "@/spaces/model"
import { refusalSchema, type Refusal } from "@/spaces/refusal"

type Outcome = OutputOf<"Code">["outcome"]

export const SNIPPET_LANGUAGE = "typescript"
export const PRINTED = "Printed"
export const RETURNED = "Returned"
const REFUSED = "Refused"
const refusedStateSchema = z.object({ refusal: refusalSchema })

const parsedByValue = new WeakMap<object, ToolOutput | null>()
const callsByEntry = new WeakMap<BatchEntry | CodeCall, NestedCall>()

/** Outputs made to be looked at, and the todo list, which a call inside another one shows open. */
const SHOWN_OUTPUTS: ReadonlySet<OutputKind> = new Set(["Image", "SavedImage", "HtmlRender", "SvgRender", "TodoList"])

const EXECUTIONS: Record<BatchEntry["status"], Execution> = {
  Drafting: "drafting",
  Pending: "queued",
  AwaitingApproval: "awaitingApproval",
  Running: "running",
  Success: "succeeded",
  Error: "failed",
}

const HOST_EXECUTIONS: Record<CodeCall["status"], Execution> = {
  running: "running",
  success: "succeeded",
  error: "failed",
  refused: "failed",
}

/** A child left behind carries no abandonment of its own. It is reported
 * only once it settled, and only a succeeded row says it ran to the end:
 * an error row may also have been cut off. */
const LEFT_BEHIND: Partial<Record<BatchEntry["status"], LeftBehind>> = {
  Success: { reason: "other", finished: true },
  Error: { reason: "other", finished: null },
}

/** A call made inside another one, by a batch or a snippet, in the shape the row draws. */
export interface NestedCall {
  decisions?: readonly Decision[]
  tool: string
  execution: Execution
  target: string
  qualifier?: string
  annotation?: string
  durationMs?: number
  source?: { code: string; language: string }
  output?: unknown
  input?: unknown
  error?: string
  /** Open until the reader closes it, as a call that changed something is. */
  opened: boolean
  provenance?: Exclude<Provenance, "ordinary">
  revised?: boolean
  abandoned?: LeftBehind
  /** A snippet's `decide()` or `rerank()` answer, drawn in place of its output. */
  answer?: DecisionAnswer
  /** Where this call ran: the key of the row of the outermost call, which
   * keeps what this one prints while it runs, and the id this one ran under. */
  ranBy?: Runner
}

/** A call that runs calls of its own: the key of the row that shows it, the
 * outermost call's, and the id it ran under. */
export interface Runner {
  key: string
  id: string
}

/** The call a row shows, as the runner of the calls it makes, or nothing
 * where no row is known. The row's own key, not one derived from the call's
 * id, because a side thread leads every key with its exchange's. */
export function rowRunner(row: Pick<ToolItem, "key" | "id"> | null | undefined): Runner | undefined {
  return row ? { key: row.key, id: row.id } : undefined
}

/** Where `runner` ran its `index`th call, or nothing where no call is known to have. */
function ranByCall(runner: Runner | undefined, index: number): Runner | undefined {
  return runner && { key: runner.key, id: childCallId(runner.id, index) }
}

/** The state a child's row draws. A child adopted with changed arguments
 * reads `Error` only because its result carries the notice that the changed
 * call did not run, so how its own run ended is not known. */
function executionOf(entry: BatchEntry): Execution {
  return entry.revised && entry.status === "Error" ? "unknown" : EXECUTIONS[entry.status]
}

/** A batch entry as a nested call, run by the batch `ranBy` names. */
function batchCall(entry: BatchEntry, ranBy: Runner | undefined, decisions?: readonly Decision[]): NestedCall {
  const script = entry.input && ("Code" in entry.input ? entry.input.Code : entry.input.Script)
  const left = entry.provenance === "abandoned" ? LEFT_BEHIND[entry.status] : undefined
  return {
    tool: entry.tool,
    decisions,
    execution: executionOf(entry),
    target: entry.summary,
    annotation: entry.annotation,
    source: script,
    output: entry.output,
    input: entry.raw_input,
    opened: entry.effect === "mutating" || entry.revised === true,
    ...(ranBy === undefined ? {} : { ranBy }),
    ...(entry.provenance === undefined ? {} : { provenance: entry.provenance }),
    ...(entry.revised ? { revised: true } : {}),
    ...(left === undefined ? {} : { abandoned: left }),
  }
}

/** Each entry of the batch `runner` as a nested call, with the decisions taken about it. */
export function batchCalls(entries: readonly BatchEntry[], runner: Runner | undefined, decisions?: readonly Decision[]): NestedCall[] {
  return entries.map((entry, i) => {
    const ranBy = ranByCall(runner, i)
    return batchCall(entry, ranBy, decisions?.filter((d) => d.subject === ranBy?.id))
  })
}

/** A host call a snippet made as a nested call, run by the snippet `ranBy` names. */
function hostCall(call: CodeCall, ranBy: Runner | undefined): NestedCall {
  const answer = call.status === "success" ? decisionAnswer(call) : null
  return {
    ...(ranBy === undefined ? {} : { ranBy }),
    tool: call.hosted?.tool ?? `${call.server}.${call.tool}`,
    execution: HOST_EXECUTIONS[call.status],
    target: answer ? answerSummary(answer) : (call.title ?? call.called_as ?? `${call.server}.${call.tool}`),
    qualifier: call.status === "refused" ? REFUSED : undefined,
    annotation: call.hosted?.annotation,
    durationMs: call.duration_ms,
    source: call.hosted?.input && ("Code" in call.hosted.input ? call.hosted.input.Code : call.hosted.input.Script),
    output: call.hosted?.output ?? (call.output && { Mcp: call.output }),
    input: call.input,
    error: call.error ?? call.failure,
    opened: answer !== null || call.hosted?.effect === "mutating",
    ...(answer ? { answer } : {}),
  }
}

/** Each host call the snippet `runner` made as a nested call, with the decisions taken about it. */
export function snippetCalls(calls: readonly CodeCall[] | undefined, runner: Runner | undefined, decisions?: readonly Decision[]): NestedCall[] {
  return (calls ?? []).map((call, i) => {
    const ranBy = ranByCall(runner, i)
    const nested = hostCall(call, ranBy)
    return decisions === undefined ? nested : { ...nested, decisions: decisions.filter((d) => d.subject === ranBy?.id) }
  })
}

/** How a run that did not finish well ended; a running or finished run says nothing here. */
export function snippetEnding(outcome: Outcome): string | null {
  switch (outcome.status) {
    case "running":
    case "completed":
      return null
    case "cancelled":
      return "Cancelled"
    case "raised":
      return `Threw ${outcome.kind}: ${outcome.message}`
    case "rejected":
      return `Did not pass the type check: ${outcome.message}`
    case "limited":
      return `Stopped at a limit: ${outcome.message}`
    case "unavailable":
      return `Could not run: ${outcome.message}`
    case "timed_out":
      return `Timed out after ${outcome.after_secs}s`
  }
}

/** One line for the promises a snippet let reject with nothing awaiting
 * them: how many, and the first. */
export function snippetUnobserved(unobserved: OutputOf<"Code">["unobserved"]): string | null {
  const first = unobserved?.rejections?.[0]
  if (!first) return null
  const count = (unobserved?.rejections?.length ?? 0) + (unobserved?.more ?? 0)
  const code = first.code ? ` (${first.code})` : ""
  return `${count} unawaited ${count === 1 ? "rejection" : "rejections"}: ${first.name}${code}: ${first.message}`
}

/** The snippet a call runs, from its input, for a run whose output has not said it yet. */
export function snippetSource(input: unknown): string {
  return typeof input === "object" && input !== null && "code" in input && typeof input.code === "string" ? input.code : ""
}

/** A nested call's output, where it reads as one. */
export function parsedOutput(value: unknown): ToolOutput | null {
  if (value === undefined) return null
  if (typeof value !== "object" || value === null) return parse(value)
  const known = parsedByValue.get(value)
  if (known !== undefined) return known
  const parsed = parse(value)
  parsedByValue.set(value, parsed)
  return parsed
}

function parse(value: unknown): ToolOutput | null {
  const parsed = toolOutputSchema.safeParse(value)
  return parsed.success ? parsed.data : null
}

/** The nested call an entry made under `ranBy`, the one made before while
 * neither changed, so a progress frame leaves the calls it did not touch alone. */
function sameCall<T extends BatchEntry | CodeCall>(entry: T, ranBy: Runner | undefined, make: (entry: T, ranBy: Runner | undefined) => NestedCall): NestedCall {
  const known = callsByEntry.get(entry)
  if (known !== undefined && known.ranBy?.key === ranBy?.key && known.ranBy?.id === ranBy?.id) return known
  const call = make(entry, ranBy)
  callsByEntry.set(entry, call)
  return call
}

/** The calls `output` ran as nested calls of `runner`: a batch's entries or a snippet's host calls. */
function callsOf(output: ToolOutput | null, runner: Runner | undefined): NestedCall[] {
  if (output === null) return []
  if ("Batch" in output) return output.Batch.entries.map((entry, index) => sameCall(entry, ranByCall(runner, index), batchCall))
  return "Code" in output ? (output.Code.calls ?? []).map((call, index) => sameCall(call, ranByCall(runner, index), hostCall)) : []
}

/** The calls the batch or snippet `call` ran, as nested calls of it. */
export function innerCalls(call: NestedCall): NestedCall[] {
  return callsOf(parsedOutput(call.output), call.ranBy)
}

/** The calls the batch or snippet of the row `root` ran so far, as nested calls of it. */
export function rowCalls(root: ToolItem): NestedCall[] {
  const output = root.call.structured?.output
  return callsOf(output === undefined || "deferred" in output ? null : output, rowRunner(root))
}

/** The call `id` that the batch or snippet of the row `root` ran, itself or through
 * calls of its own, as its row draws it, or null where its output does not hold it yet. */
export function nestedCallOf(root: ToolItem, id: string): NestedCall | null {
  let calls = rowCalls(root)
  let found: NestedCall | null = null
  for (const index of childPath(root.id, id)) {
    found = calls[index] ?? null
    if (found === null) return null
    calls = innerCalls(found)
  }
  return found
}

/** What a space refused, with the error the call got for it, unless its output is not loaded. */
export interface CallRefusal {
  refusal: SpaceRefusal
  text?: string
}

/** Every refusal in `output` and in the outputs of the calls it ran. A plugin writes its own state, so that names none. */
function refusalsIn(output: ToolOutput | DeferredOutput | null): { refusal: Refusal; text?: string }[] {
  if (output === null) return []
  if ("deferred" in output) return (output.refusals ?? []).map(({ refusal }) => ({ refusal }))
  if ("Batch" in output) return output.Batch.entries.flatMap((entry) => refusalsIn(parsedOutput(entry.output)))
  if ("Code" in output) {
    return (output.Code.calls ?? []).flatMap(({ refusal, error, hosted }) => [
      ...(refusal === undefined ? [] : [{ refusal, text: error }]),
      ...refusalsIn(parsedOutput(hosted?.output)),
    ])
  }
  if (!("Plain" in output) || output.Plain.lua_provenance !== undefined) return []
  const state = refusedStateSchema.safeParse(output.Plain.state)
  return state.success ? [{ refusal: state.data.refusal, text: output.Plain.text }] : []
}

/** What the limits of spaces refused of `call` and of the calls it ran, each distinct refusal once and with its last error. */
export function refusalsOf({ structured }: Pick<ToolCallState, "structured">): CallRefusal[] {
  const distinct = new Map<string, CallRefusal>()
  for (const { refusal, text } of refusalsIn(structured?.output ?? null)) {
    if (isBySpace(refusal)) distinct.set(JSON.stringify(refusal), { refusal, text })
  }
  return [...distinct.values()]
}

function toneOf(execution: Execution, warned: boolean): Tone {
  if (execution === "failed") return "failed"
  if (execution === "awaitingApproval") return "attention"
  return execution === "succeeded" && warned ? "warning" : null
}

/** The header of a nested call whose output parsed as `output`, as a call of
 * the turn's own reads, with how it came to run. */
export function nestedHeader(call: NestedCall, output: ToolOutput | null): HeaderParts {
  const entry = toolEntry(null, call.tool)
  const problem = call.execution === "succeeded" ? outputProblem(output) : null
  return provenanceParts(
    {
      execution: call.execution,
      problem,
      abandoned: false,
      state: problem === null ? STATE_LABELS[call.execution] : PROBLEM_LABELS[problem].state,
      verb: verbFor(call.execution, call.tool, entry.verbs, undefined, problem !== "notApplied"),
      target: brief(call.target),
      literal: !!entry.literal,
      qualifier: call.qualifier ?? exitLabel(output) ?? (call.execution === "failed" ? STATE_LABELS.failed : problem && PROBLEM_LABELS[problem].state),
      annotation: call.annotation ?? null,
      chips: [],
      tone: toneOf(call.execution, problem !== null || foundNothing(output)),
      clock: clockOf(call, entry.timed),
    },
    call
  )
}

/** Whether a nested call shows open before the reader opens or closes it:
 * one that changed something, failed, or holds an output made to be looked at. */
export function nestedOpened(call: NestedCall, output: ToolOutput | null): boolean {
  return call.opened || isFailure(call) || (output !== null && SHOWN_OUTPUTS.has(kindOf(output)))
}
