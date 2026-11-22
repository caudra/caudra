import { memo, useContext, useMemo } from "react"

import { Markdown } from "#web/chat/markdown"
import { ChildActions, ChildCalls } from "#web/chat/subagent-card"
import { Details } from "#web/chat/tools/bodies/kit"
import { Qualifier } from "#web/chat/tools/header"
import { ServicesContext, useChildCalls, useShownItem } from "@/chat/transcript"
import type { Subagent, ToolCallState } from "@/chat/types"
import { TaskLink } from "#web/orchestration/task-link"

import { ChildFacts, ChildFrame, ChildTime, ChildUsage, COMPACT_LINK, Ending, NESTED_DEPTH, StandingIcons, StepLine, StepList } from "../delegation-card"
import { useDelegated, useParent, useSubagent } from "../source"
import { childAsking, childStanding } from "@/chat/children/standing"
import { DELEGATED, DELEGATING } from "@/chat/children/words"
import { cardKind } from "@/chat/children/vendor/links"

/** How the server titles a child's call on its parent's transcript: the child's label, then the call's own title. */
const TITLE_SEPARATOR = ": "
/** What heads the report a working child sent last. */
const AGENT_REPORT = "Agent report"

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

/** A Vendor child's card, drawn as a delegation's is, with its latest calls:
 * under the call that started it, whose verb its head leaves out but whose
 * restored title may not name the child; or a row of its own until the page
 * knows that call. Its id is in the Tasks panel it links to. */
export function VendorCard({ subagent, underCall = false }: { subagent: Subagent; underCall?: boolean }) {
  const asking = useParent((session) => childAsking(session, subagent.id))
  const standing = useMemo(() => childStanding(subagent, asking), [subagent, asking])
  const working = subagent.state === "working"
  const { sessionId } = useContext(ServicesContext)
  return (
    <ChildFrame data-testid="subagent" data-child={subagent.id} data-state={subagent.state} data-standing={standing.word} tone={standing.tone} head={
      <>
        <StandingIcons standing={standing} />
        {!underCall && <span className="tool-verb">{working ? DELEGATING : DELEGATED}</span>}
        <span className="tool-target delegation-label" title={subagent.label}>{subagent.label}</span>
        <Qualifier text={standing.word} hidden />
        <ChildTime subagent={subagent} />
      </>
    }>
      <ChildFacts subagent={subagent} />
      {working && subagent.activity && <p className="child-facts">{subagent.activity}</p>}
      <VendorSteps subagentId={subagent.id} label={subagent.label} depth={0} />
      {subagent.error && subagent.state !== "failed" && <p className="delegation-error">{subagent.error}</p>}
      {working && subagent.output && (
        <Details title={AGENT_REPORT}>
          <Markdown text={subagent.output} />
        </Details>
      )}
      <Ending subagent={subagent} />
      <ChildUsage subagent={subagent} />
      <ChildCalls id={subagent.id} />
      <ChildActions sessionId={sessionId} id={subagent.id} kind="subagent" label={subagent.label} active={working}>
        <TaskLink taskId={subagent.id} className={COMPACT_LINK} />
        {working && <TaskLink taskId={subagent.id} className={COMPACT_LINK}>Guide</TaskLink>}
      </ChildActions>
    </ChildFrame>
  )
}
