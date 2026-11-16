import { memo, useContext, useMemo } from "react"

import { formatElapsed } from "@/chat/clock"
import { Markdown } from "@/chat/markdown"
import { ChildControls } from "@/chat/subagent-card"
import { Details } from "@/chat/tools/bodies/kit"
import { ServicesContext, useChildCalls, useShownItem } from "@/chat/transcript"
import type { Subagent, ToolCallState } from "@/chat/types"
import { Badge } from "@/components/ui/badge"
import { TaskLink } from "@/orchestration/task-link"

import { NESTED_DEPTH, StepLine, StepList } from "../delegation-card"
import { useDelegated, useParent, useSubagent } from "../source"
import { cardKind } from "./links"

/** How the server titles a child's call on its parent's transcript: the child's label, then the call's own title. */
const TITLE_SEPARATOR = ": "

/** The Vendor child the delegating call started, where it started one. */
export function useVendorChild(subagentId: string | undefined): Subagent | undefined {
  return useParent((session) => {
    const row = subagentId === undefined ? undefined : session?.subagents.find((candidate) => candidate.id === subagentId)
    return cardKind(row) === "vendor" ? row : undefined
  })
}

/** The call titled as the child's own conversation titles it, without the label the parent's transcript adds. */
function ownTitled(call: ToolCallState, label: string): ToolCallState {
  const prefix = `${label}${TITLE_SEPARATOR}`
  return call.title.startsWith(prefix) ? { ...call, title: call.title.slice(prefix.length) } : call
}

/** A Vendor child's call, with the calls of any child it started under it. */
const VendorStep = memo(function VendorStep({ id, label, depth }: { id: string; label: string; depth: number }) {
  const item = useShownItem(id)
  const nested = useDelegated(item, useContext(ServicesContext).sessionId)
  const nestedLabel = useSubagent(nested ?? "")?.label
  const call = item?.type === "tool" ? item.call : null
  const own = useMemo(() => (call === null ? null : ownTitled(call, label)), [call, label])
  if (own === null) return null
  return (
    <StepLine call={own}>
      {nested !== undefined && depth < NESTED_DEPTH && <VendorSteps subagentId={nested} label={nestedLabel ?? nested} depth={depth + 1} />}
    </StepLine>
  )
})

/** The latest calls of the Vendor child `subagentId`, titled without its `label`. */
function VendorSteps({ subagentId, label, depth }: { subagentId: string; label: string; depth: number }) {
  const keys = useChildCalls(subagentId)
  return <StepList keys={keys} depth={depth} step={(key) => <VendorStep key={key} id={key} label={label} depth={depth} />} />
}

/** A Vendor child's card, with its latest calls: under the call that started
 * it, or a row of its own until the page knows that call. */
export function VendorCard({ subagent }: { subagent: Subagent }) {
  return (
    <section className="flex flex-col gap-2 rounded-lg border p-3 text-xs" data-testid="subagent" data-child={subagent.id} data-state={subagent.state}>
      <div className="flex items-center gap-2">
        <span className="min-w-0 flex-1 break-words font-medium">{subagent.label}</span>
        <Badge variant={subagent.state === "failed" ? "destructive" : "secondary"}>{subagent.state}</Badge>
      </div>
      <p className="font-mono text-muted-foreground">{subagent.id}</p>
      <p className="text-muted-foreground">
        {subagent.model}
        {subagent.toolCalls !== undefined && ` · ${subagent.toolCalls} calls`}
        {subagent.durationMs !== undefined && ` · ${formatElapsed(subagent.durationMs)}`}
        {subagent.promptId && ` · prompt ${subagent.promptId}`}
      </p>
      {subagent.activity && <p>{subagent.activity}</p>}
      {subagent.tokens !== null && <p>{subagent.tokens.toLocaleString()} tokens</p>}
      {subagent.error && <p className="text-destructive">{subagent.error}</p>}
      <VendorSteps subagentId={subagent.id} label={subagent.label} depth={0} />
      <ChildControls id={subagent.id} kind="subagent" active={subagent.state === "working"} />
      <TaskLink taskId={subagent.id} />
      {subagent.state === "working" && <TaskLink taskId={subagent.id}>Guide</TaskLink>}
      {subagent.output && (
        <Details title="Agent report">
          <Markdown text={subagent.output} />
        </Details>
      )}
    </section>
  )
}
