import { useContext, useMemo } from "react"

import { toolOutputSchema } from "@/acp/structured"
import { brief } from "@/chat/budget"
import { CodeBlock } from "#web/chat/code-block"
import { RowDetails, useRowDetailsKey } from "#web/chat/row-details"
import { CopyMenuItem } from "#web/chat/row-menu"
import { STICKY_SCOPE } from "#web/chat/sticky"
import { copyValue } from "@/chat/tools/model"
import { Entries, kindOf, Text, type OutputKind } from "#web/chat/tools/bodies/kit"
import { FallbackBody, OutputBody } from "#web/chat/tools/bodies/output"
import { ToolHeader } from "#web/chat/tools/header"
import { DecisionAnswerBody } from "#web/chat/tools/bodies/decision-answer"
import type { DecisionAnswer } from "@/chat/tools/decision-answers"
import { clockOf, exitLabel, foundNothing, isFailure, outputProblem, PROBLEM_LABELS, provenanceParts, rowName, STATE_LABELS, toolDetails, verbFor, type HeaderParts, type LeftBehind, type Tone } from "@/chat/tools/model"
import { Nest } from "#web/chat/tools/nesting"
import { useOpen } from "#web/chat/tools/pins"
import { ProvenanceNote } from "#web/chat/tools/provenance"
import { toolIcons } from "#web/chat/tools/icons"
import { toolEntry } from "@/chat/tools/registry"
import { ServicesContext } from "@/chat/transcript"
import type { Decision, Execution, Provenance } from "@/chat/types"

/** Outputs made to be looked at, and the todo list, which a call inside another one shows open. */
const SHOWN_OUTPUTS: ReadonlySet<OutputKind> = new Set(["Image", "SavedImage", "HtmlRender", "TodoList"])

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
}

function toneOf(execution: Execution, warned: boolean): Tone {
  if (execution === "failed") return "failed"
  if (execution === "awaitingApproval") return "attention"
  return execution === "succeeded" && warned ? "warning" : null
}

/** One call inside another, drawn by the same header and the same bodies as a
 * call of the turn's own, its pin kept under its parent's `scope`. */
function NestedRow({ call, depth, scope }: { call: NestedCall; depth: number; scope: string }) {
  const { sessionId = "" } = useContext(ServicesContext)
  const output = useMemo(() => {
    const parsed = call.output === undefined ? null : toolOutputSchema.safeParse(call.output)
    return parsed?.success ? parsed.data : null
  }, [call.output])
  const [open, setOpen] = useOpen(`${sessionId}:${scope}`, call.opened || isFailure(call) || (output !== null && SHOWN_OUTPUTS.has(kindOf(output))))
  const entry = toolEntry(null, call.tool)
  const problem = call.execution === "succeeded" ? outputProblem(output) : null
  const parts: HeaderParts = {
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
  }
  const shown = provenanceParts(parts, call)
  const details = toolDetails({ ...call, toolName: call.tool })
  const detailsKey = useRowDetailsKey(details, true)
  return (
    <section className={`tool ${STICKY_SCOPE}`} data-testid="nested-call" data-nested data-status={call.execution} data-tool={call.tool} data-provenance={call.provenance} {...detailsKey.row}>
      <ToolHeader
        parts={shown}
        decisions={call.decisions}
        icon={toolIcons[entry.icon]}
        open={open}
        onToggle={() => setOpen(!open)}
        details={<RowDetails {...details} label={rowName(shown)} placement="trailing" {...detailsKey.control}><CopyMenuItem kind={call.tool === "shell" && call.source ? "copyCommand" : "copyInput"} noun={call.tool === "shell" && call.source ? "Command" : "Input"} text={call.source?.code ?? copyValue(call.input)} /><CopyMenuItem kind="copyOutput" noun="Output" text={copyValue(call.output ?? call.error)} /></RowDetails>}
      />
      {open && (
        <Nest>
          <div className="tool-body">
            {call.source && <CodeBlock text={call.source.code} language={call.source.language} />}
            {call.answer ? <DecisionAnswerBody answer={call.answer} /> : output ? <OutputBody output={output} depth={depth + 1} scope={scope} input={call.input} /> : call.output !== undefined && <FallbackBody value={call.output} />}
            {call.error && <Text text={call.error} />}
            <ProvenanceNote call={call} />
          </div>
        </Nest>
      )}
    </section>
  )
}

/** Calls inside a call, a page at a time, each a row of its own. */
export function NestedCalls({ calls, depth, scope }: { calls: readonly NestedCall[]; depth: number; scope: string }) {
  return (
    <div className="tool-nested">
      <Entries entries={calls}>{(call, index) => <NestedRow key={index} call={call} depth={depth} scope={`${scope}/${index}`} />}</Entries>
    </div>
  )
}
