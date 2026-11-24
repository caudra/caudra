import { BotIcon } from "lucide-react"
import { memo, useContext, useMemo, useState } from "react"

import { Markdown } from "#web/chat/markdown"
import { ChildCalls, ChildMenu } from "#web/chat/subagent-card"
import { Details } from "#web/chat/tools/bodies/kit"
import { ServicesContext, useChildCalls, useShownItem } from "@/chat/transcript"
import type { Subagent, ToolCallState } from "@/chat/types"
import { openChildOf, useApp } from "@/store"

import { CardTitle, ChildDetails, ChildFrame, ChildSummary, ChildTime, NESTED_DEPTH, OpenConversation, standingTone, StepLine, StepList, stepText, SummaryLine } from "../delegation-card"
import { useDelegated, useParent, useSubagent } from "../source"
import { childAsking, childStanding } from "@/chat/children/standing"
import { SUBAGENT } from "@/chat/children/words"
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

/** What the Vendor child does now, while it works: what it says it does, else its latest call, titled without its label. */
function useVendorActivity(subagent: Subagent): string | null {
  const keys = useChildCalls(subagent.id)
  const item = useShownItem(keys.at(-1) ?? "")
  const call = item?.type === "tool" ? item.call : null
  const working = subagent.state === "working"
  return useMemo(() => (working ? subagent.activity || (call === null ? null : stepText(ownTitled(call, subagent.label))) : null), [working, subagent.activity, subagent.label, call])
}

/** A Vendor child's card, drawn as a delegation's is: under the call that
 * started it, or a row of its own until the page knows that call. Its latest
 * calls and the whole transcript fold under Details. */
export function VendorCard({ subagent }: { subagent: Subagent }) {
  const asking = useParent((session) => childAsking(session, subagent.id))
  const standing = useMemo(() => childStanding(subagent, asking), [subagent, asking])
  const working = subagent.state === "working"
  const { sessionId } = useContext(ServicesContext)
  const shown = useApp((state) => sessionId !== undefined && openChildOf(state, sessionId) === subagent.id)
  const [said, say] = useState<string | null>(null)
  const activity = useVendorActivity(subagent)
  return (
    <ChildFrame data-testid="subagent" data-child={subagent.id} data-state={subagent.state} data-standing={standing.word} aria-current={shown || undefined} tone={standing.tone} head={
      <>
        <CardTitle icon={BotIcon} kind={SUBAGENT} label={subagent.label} status={standing.word} tone={standingTone(standing, subagent.state)} live={standing.execution === "running"} />
        <ChildTime subagent={subagent} />
        <ChildMenu sessionId={sessionId} id={subagent.id} kind="subagent" label={subagent.label} active={working} say={say} />
      </>
    }>
      <ChildSummary line={<SummaryLine subagent={subagent} activity={activity} />} error={subagent.error} said={said}>
        {sessionId && <OpenConversation sessionId={sessionId} subagentId={subagent.id} />}
      </ChildSummary>
      <ChildDetails subagent={subagent} steps={<VendorSteps subagentId={subagent.id} label={subagent.label} depth={0} />} meta={activity !== null}>
        {working && subagent.output && (
          <Details title={AGENT_REPORT}>
            <Markdown text={subagent.output} />
          </Details>
        )}
        <ChildCalls id={subagent.id} />
      </ChildDetails>
    </ChildFrame>
  )
}
