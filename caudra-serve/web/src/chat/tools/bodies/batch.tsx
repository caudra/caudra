import { useContext, useMemo } from "react"

import type { BatchEntry } from "@/acp/structured"
import type { BodyProps, OutputOf } from "#web/chat/tools/bodies/kit"
import { NestedCalls, ranByCall, type NestedCall } from "#web/chat/tools/bodies/nested"
import type { LeftBehind } from "@/chat/tools/model"
import { CallDecisionContext } from "#web/chat/tools/decisions"
import type { Decision, Execution } from "@/chat/types"

const EXECUTIONS: Record<BatchEntry["status"], Execution> = {
  Drafting: "drafting",
  Pending: "queued",
  AwaitingApproval: "awaitingApproval",
  Running: "running",
  Success: "succeeded",
  Error: "failed",
}

/** A child left behind carries no abandonment of its own. It is reported
 * only once it settled, and only a succeeded row says it ran to the end:
 * an error row may also have been cut off. */
const LEFT_BEHIND: Partial<Record<BatchEntry["status"], LeftBehind>> = {
  Success: { reason: "other", finished: true },
  Error: { reason: "other", finished: null },
}

/** The state a child's row draws. A child adopted with changed arguments
 * reads `Error` only because its result carries the notice that the changed
 * call did not run, so how its own run ended is not known. */
function executionOf(entry: BatchEntry): Execution {
  return entry.revised && entry.status === "Error" ? "unknown" : EXECUTIONS[entry.status]
}

/** A batch entry as a nested call, run by the batch `ranBy` names. */
function batchCall(entry: BatchEntry, ranBy: NestedCall["ranBy"], decisions?: readonly Decision[]): NestedCall {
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

/** Each call of a batch as a row of its own, nested under the batch, or the card of the child it started. */
export function BatchBody({ value, depth, scope }: BodyProps<OutputOf<"Batch">>) {
  const item = useContext(CallDecisionContext)
  const id = item?.id
  const decisions = depth === 0 ? item?.decisions : undefined
  const calls = useMemo(
    () =>
      value.entries.map((entry, i) => {
        const ranBy = ranByCall(id, i)
        return batchCall(entry, ranBy, decisions?.filter((d) => d.subject === ranBy?.id))
      }),
    [value.entries, decisions, id]
  )
  return <NestedCalls calls={calls} depth={depth} scope={scope} />
}
