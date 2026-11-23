import { useContext, useMemo } from "react"

import type { BodyProps, OutputOf } from "#web/chat/tools/bodies/kit"
import { NestedCalls } from "#web/chat/tools/bodies/nested"
import { batchCalls, rowRunner } from "@/chat/tools/nested"
import { CallDecisionContext } from "#web/chat/tools/decisions"

/** Each call of a batch as a row of its own, nested under the batch, or the card of the child it started. */
export function BatchBody({ value, depth, scope, runner }: BodyProps<OutputOf<"Batch">>) {
  const item = useContext(CallDecisionContext)
  const calls = useMemo(() => batchCalls(value.entries, runner ?? rowRunner(item), item?.decisions), [value.entries, runner, item])
  return <NestedCalls calls={calls} depth={depth} scope={scope} />
}
