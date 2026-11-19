import { useContext, useMemo } from "react"

import type { CodeCall } from "@/acp/structured"
import { CallDecisionContext } from "#web/chat/tools/decisions"
import { jsonTree, printedPieces } from "@/chat/json-tree"
import { CodeBlock } from "#web/chat/code-block"
import { answerSummary, decisionAnswer } from "@/chat/tools/decision-answers"
import { JsonTree } from "#web/chat/tools/bodies/json-tree"
import { Caption, Entries, Text, type BodyProps, type OutputOf } from "#web/chat/tools/bodies/kit"
import { NestedCalls, ranByCall, type NestedCall } from "#web/chat/tools/bodies/nested"
import type { Execution } from "@/chat/types"

type Outcome = OutputOf<"Code">["outcome"]

const SOURCE_LANGUAGE = "typescript"
const EXECUTIONS: Record<CodeCall["status"], Execution> = {
  running: "running",
  success: "succeeded",
  error: "failed",
  refused: "failed",
}
const REFUSED = "Refused"
export const PRINTED = "Printed"
export const RETURNED = "Returned"
/** How a run that did not finish well ended; a running or finished run says nothing here. */
function endOf(outcome: Outcome): string | null {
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

/** The snippet a call runs, from its input, for a run whose output has not said it yet. */
function sourceOf(input: unknown): string {
  return typeof input === "object" && input !== null && "code" in input && typeof input.code === "string" ? input.code : ""
}

function hostCall(call: CodeCall, ranBy: NestedCall["ranBy"]): NestedCall {
  const answer = call.status === "success" ? decisionAnswer(call) : null
  return {
    ...(ranBy === undefined ? {} : { ranBy }),
    tool: call.hosted?.tool ?? `${call.server}.${call.tool}`,
    execution: EXECUTIONS[call.status],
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

/** A value the snippet returned: a tree where it reads as JSON, its text otherwise. */
function Returned({ text }: { text: string }) {
  const value = useMemo(() => jsonTree(text), [text])
  return value === null ? <Text text={text} /> : <JsonTree value={value} source={text} />
}

/** A snippet: its source, the host calls it made as rows of their own, what
 * it printed, what it returned, and how it ended where it did not end well. */
export function CodeBody({ value, depth, scope, input }: BodyProps<OutputOf<"Code">>) {
  const id = useContext(CallDecisionContext)?.id
  const calls = useMemo(
    () => (value.calls ?? []).map((call, i) => hostCall(call, ranByCall(id, i))),
    [value.calls, id]
  )
  const prints = useMemo(() => printedPieces(value.stdout ?? ""), [value.stdout])
  const source = value.code || sourceOf(input)
  const outcome = endOf(value.outcome)
  return (
    <>
      {source && <CodeBlock text={source} language={SOURCE_LANGUAGE} />}
      {calls.length > 0 && <NestedCalls calls={calls} depth={depth} scope={scope} />}
      {value.stdout && (
        <>
          <Caption>{PRINTED}</Caption>
          <Entries entries={prints}>
            {(piece, index) =>
              piece.value === null ? (
                <Text key={index} text={piece.text} />
              ) : (
                <JsonTree key={index} value={piece.value} source={piece.text} />
              )
            }
          </Entries>
        </>
      )}
      {value.result && (
        <>
          <Caption>{RETURNED}</Caption>
          <Returned text={value.result} />
        </>
      )}
      {outcome && <p className="text-destructive" data-outcome={value.outcome.status}>{outcome}</p>}
      {value.state_note && <p className="text-muted-foreground">{value.state_note}</p>}
    </>
  )
}
