import { useMemo } from "react"

import type { BatchEntry } from "@/acp/structured"
import type { BodyProps, OutputOf } from "@/chat/tools/bodies/kit"
import { NestedCalls, type NestedCall } from "@/chat/tools/bodies/nested"
import type { Execution } from "@/chat/types"

const EXECUTIONS: Record<BatchEntry["status"], Execution> = {
  Drafting: "drafting",
  Pending: "queued",
  AwaitingApproval: "awaitingApproval",
  Running: "running",
  Success: "succeeded",
  Error: "failed",
}

/** A batch entry as a nested call. Its `provenance` and `revised` are not drawn yet. */
function batchCall(entry: BatchEntry): NestedCall {
  const script = entry.input && ("Code" in entry.input ? entry.input.Code : entry.input.Script)
  return {
    tool: entry.tool,
    execution: EXECUTIONS[entry.status],
    target: entry.summary,
    annotation: entry.annotation,
    source: script,
    output: entry.output,
    input: entry.raw_input,
    opened: entry.effect === "mutating",
  }
}

/** Each call of a batch as a row of its own, nested under the batch. */
export function BatchBody({ value, depth, scope }: BodyProps<OutputOf<"Batch">>) {
  const calls = useMemo(() => value.entries.map(batchCall), [value.entries])
  return <NestedCalls calls={calls} depth={depth} scope={scope} />
}
