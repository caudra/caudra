import { BotIcon, SquareIcon } from "lucide-react"
import { memo, useContext, useMemo, useState, type ComponentProps, type ReactNode } from "react"

import { formatElapsed } from "@/chat/clock"
import { Clock } from "#web/chat/clock-leaf"
import { Markdown } from "#web/chat/markdown"
import { useRowDetailsKey } from "#web/chat/row-details"
import { ChatRowMenu } from "#web/chat/row-menu"
import { COPY_SKIP } from "#web/chat/selection-markdown"
import { measureHeader, STICKY_HEADER, STICKY_SCOPE } from "#web/chat/sticky"
import { Details } from "#web/chat/tools/bodies/kit"
import { Qualifier, StateSlot } from "#web/chat/tools/header"
import { useHeldHeight } from "#web/chat/tools/held-height"
import { headerOf, toolDetails } from "@/chat/tools/model"
import { Nest, useNestingDepth } from "#web/chat/tools/nesting"
import { toolIcons } from "#web/chat/tools/icons"
import { toolEntry } from "@/chat/tools/registry"
import { headerDecisions } from "@/chat/decisions"
import { DecisionChips } from "#web/chat/tools/decisions"
import { formatCost } from "@/chat/turn/facts"
import { transcriptKeys, type Turns } from "@/chat/turns"
import type { Subagent, ToolCallState, ToolItem, Transcript } from "@/chat/types"
import { GUIDANCE_CAME_BACK } from "@/composer/task-lanes"
import { Button } from "#web/components/ui/button"
import { cn } from "#web/lib/utils"
import { returnedOf, useApp } from "@/store"

import { BackgroundChild } from "./background-child"
import { childSessionOf } from "@/chat/children/session"
import { ParentContext, useDelegated, useParent, useStanding, useSubagent } from "./source"
import { childEnding, type Standing } from "@/chat/children/standing"
import { BRIEF, DELEGATED, DELEGATING, earlierSteps, ENDINGS, OPEN_CONVERSATION, thinkingText, tokensText, toolCountText } from "@/chat/children/words"
import "./children.css"

/** How many of a child's latest steps its card lists; the rest it counts. */
export const SHOWN_STEPS = 6
/** How deep the card lists the steps of children its child started. */
export const NESTED_DEPTH = 2
/** How the server says a child does not think, the configured level or the one a model reports, which the card leaves unsaid. */
const NO_THINKING = new Set(["off", "none"])
/** Names the button that opened a child's conversation, for focus to return to. */
export const OPENS_CHILD = "data-opens-child"
const NO_STEPS: readonly string[] = []
/** A link in a child's frame: a row tall under a fine pointer, a touch target under any other. */
export const COMPACT_LINK = "pointer-fine:min-h-6"
/** Each conversation's calls by its turns, which are new whenever an item
 * joins, so a store change elsewhere walks no transcript. */
const stepsByTurns = new WeakMap<Turns, readonly string[]>()

function sameKeys(a: readonly string[], b: readonly string[]): boolean {
  return a.length === b.length && a.every((key, index) => key === b[index])
}

/** The calls a child's conversation shows, as item keys in order. */
export function stepKeys(transcript: Transcript | undefined): readonly string[] {
  if (transcript === undefined) return NO_STEPS
  const known = stepsByTurns.get(transcript.turns)
  if (known !== undefined) return known
  const keys = transcriptKeys(transcript.turns).filter((key) => transcript.entities[key]?.type === "tool")
  stepsByTurns.set(transcript.turns, keys)
  return keys
}

/** A line of facts about a child or a task, leaving out the ones it does not know. */
export function Facts({ facts }: { facts: readonly (string | undefined)[] }) {
  const shown = facts.filter((fact) => fact !== undefined)
  if (shown.length === 0) return null
  return (
    <span className="child-facts">
      {shown.map((fact) => (
        <span key={fact}>{fact}</span>
      ))}
    </span>
  )
}

/** Who the child is: its model, its thinking where it thinks, and how many calls it made. */
export function ChildFacts({ subagent }: { subagent: Subagent }) {
  const steps = useParent((session) => stepKeys(session?.childConversations[subagent.id]?.shown).length)
  const calls = Math.max(subagent.toolCalls ?? 0, steps)
  return (
    <Facts
      facts={[
        subagent.model,
        subagent.thinking === undefined || NO_THINKING.has(subagent.thinking) ? undefined : thinkingText(subagent.thinking),
        calls === 0 ? undefined : toolCountText(calls),
      ]}
    />
  )
}

/** What the child has used: its tokens, and what they cost where priced. */
export function ChildUsage({ subagent }: { subagent: Subagent }) {
  const totals = useParent((session) => session?.childConversations[subagent.id]?.live.totals)
  const tokens = Math.max(subagent.tokens ?? 0, totals === undefined ? 0 : totals.inputTokens + totals.outputTokens)
  return (
    <Facts
      facts={[
        tokens === 0 ? undefined : tokensText(tokens),
        totals !== undefined && totals.priced > 0 ? formatCost(totals.costUsd) : undefined,
      ]}
    />
  )
}

/** How long the child has run or ran. A child whose start this page never
 * learned shows no time while it works, rather than a clock from the wrong start. */
export function ChildTime({ subagent }: { subagent: Subagent }) {
  if (subagent.state === "working" && subagent.startedAt !== undefined) return <Clock since={subagent.startedAt} className="tool-clock" />
  return <span className="tool-clock">{subagent.state === "working" || subagent.durationMs === undefined ? "" : formatElapsed(subagent.durationMs)}</span>
}

/** The slot that draws how the child stands, then the icon every child
 * shares. A child stopping draws the stop glyph, not the spinner it ran under. */
export function StandingIcons({ standing }: { standing: Standing }) {
  return (
    <>
      <StateSlot execution={standing.execution} label={standing.word} problem={standing.tone === "warning"} icon={standing.execution === "cancelling" ? SquareIcon : undefined} />
      <BotIcon className="tool-icon" aria-hidden />
    </>
  )
}

/** One call of a child, as a line of its card, with what goes under it. */
export function StepLine({ call, children }: { call: ToolCallState; children?: ReactNode }) {
  const parts = useMemo(() => headerOf(call), [call])
  const Icon = toolIcons[toolEntry(call.structured?.card?.family, call.toolName).icon]
  return (
    <li data-testid="delegation-step" data-status={call.execution}>
      <div className="tool-header delegation-step" data-tone={parts.tone ?? undefined}>
        <StateSlot execution={parts.execution} label={parts.state} problem={parts.problem !== null} abandoned={parts.abandoned} />
        <Icon className="tool-icon" aria-hidden />
        <span className="tool-verb">{parts.verb}</span>
        <span className={cn("tool-target", parts.literal && "font-mono")} title={parts.target}>{parts.target}</span>
        {parts.qualifier && <Qualifier text={parts.qualifier} hidden={parts.qualifier === parts.state} />}
        <span className="tool-clock" aria-hidden />
      </div>
      {children}
    </li>
  )
}

/** The latest of a child's calls `keys` names, each a line `step` draws, and how many came before them. */
export function StepList({ keys, depth, step }: { keys: readonly string[]; depth: number; step: (key: string) => ReactNode }) {
  if (keys.length === 0) return null
  const earlier = Math.max(0, keys.length - SHOWN_STEPS)
  return (
    <ol className="delegation-steps" data-depth={depth}>
      {earlier > 0 && <li className="delegation-earlier">{earlierSteps(earlier)}</li>}
      {keys.slice(earlier).map(step)}
    </ol>
  )
}

const Step = memo(function Step({ subagentId, id, depth }: { subagentId: string; id: string; depth: number }) {
  const item = useParent((session) => session?.childConversations[subagentId]?.shown.entities[id])
  const nested = useDelegated(item, useParent((session) => (session === undefined ? undefined : childSessionOf(session, subagentId))))
  if (item?.type !== "tool") return null
  return (
    <StepLine call={item.call}>
      {nested !== undefined && nested !== subagentId && depth < NESTED_DEPTH && <Steps subagentId={nested} depth={depth + 1} />}
    </StepLine>
  )
})

/** The latest calls of the child `subagentId`, each a row, with the calls of
 * any child it started under the call that started it. */
function Steps({ subagentId, depth }: { subagentId: string; depth: number }) {
  const keys = useParent((session) => stepKeys(session?.childConversations[subagentId]?.shown), sameKeys)
  return <StepList keys={keys} depth={depth} step={(key) => <Step key={key} subagentId={subagentId} id={key} depth={depth} />} />
}

/** The frame every card of work done apart shares, a delegation's, a Vendor
 * child's and a background task's: its `head` line, then what it holds one
 * level deeper. On the timeline it is a box; under another row, a row whose
 * body hangs on one rail. Its head pins while the frame is in sight. */
export function ChildFrame({ head, tone, children, ...section }: { head: ReactNode; tone: Standing["tone"]; children: ReactNode } & Omit<ComponentProps<"section">, "className">) {
  const depth = useNestingDepth()
  return (
    <section {...section} className={`delegation ${STICKY_SCOPE}`} data-nested={depth > 0 || undefined}>
      <div ref={measureHeader} className={`tool-header delegation-head ${STICKY_HEADER}`} data-tone={tone ?? undefined}>
        {head}
      </div>
      <Nest>
        <div className="delegation-body">{children}</div>
      </Nest>
    </section>
  )
}

/** What the child said last, folded under what it is: its result, its
 * blocker, how it failed, or a report it sent. A failure says why unfolded. */
export function Ending({ subagent }: { subagent: Subagent }) {
  const ending = childEnding(subagent)
  if (ending === null) return null
  return (
    <div className="delegation-ending" data-testid="delegation-ending" data-ending={ending.title}>
      {ending.error && (
        <p className="delegation-error" data-testid="delegation-error">
          {ending.error}
        </p>
      )}
      {ending.text && (
        <Details title={ending.title} open={ending.title === ENDINGS.blocked}>
          <Markdown text={ending.text} />
        </Details>
      )}
    </div>
  )
}

/** A child the parent's call started, in place of that call: what it was
 * asked to do, how it stands, its latest steps, what it said last, and the
 * way to its conversation. While it runs, the card never gets shorter. */
export const DelegationCard = memo(function DelegationCard({ subagentId, item }: { subagentId: string; item?: ToolItem }) {
  const parent = useContext(ParentContext)
  const subagent = useSubagent(subagentId)
  const standing = useStanding(subagentId)
  const openChild = useApp((state) => state.openChild)
  const shown = useApp((state) => parent !== null && state.openChildren[parent.sessionId] === subagentId)
  const cameBack = useApp((state) => parent !== null && !!returnedOf(state, parent.sessionId, subagentId)?.length)
  const working = subagent === undefined || subagent.state === "working"
  const held = useHeldHeight(working)
  const label = subagent?.label || subagentId
  const [said, setSaid] = useState<string | null>(null)
  const details = item ? toolDetails(item.call, item.id) : { facts: [] }
  const menu = useRowDetailsKey(details, !!item)
  return (
    <ChildFrame {...(item ? menu.row : {})} ref={held} data-testid="delegation-card" data-tool={item?.call.toolName ?? undefined} data-status={item?.call.execution} data-state={subagent?.state ?? "working"} data-standing={standing.word} data-child={subagentId} aria-current={shown || undefined} tone={standing.tone} head={
      <>
        <StandingIcons standing={standing} />
        <span className="tool-verb">{working && !subagent?.background ? DELEGATING : DELEGATED}</span>
        <span className="tool-target delegation-label" title={label}>{label}</span>
        <Qualifier text={standing.word} hidden />
        {item && <DecisionChips decisions={headerDecisions(item)} />}
        {subagent && <ChildTime subagent={subagent} />}
        {item && <ChatRowMenu rowKey={item.key} {...details} label={label} placement="trailing" {...menu.control} />}
      </>
    }>
      {subagent && <ChildFacts subagent={subagent} />}
      {subagent?.prompt && (
        <div className="delegation-brief">
          <Details title={BRIEF}>
            <Markdown text={subagent.prompt} />
          </Details>
        </div>
      )}
      <Steps subagentId={subagentId} depth={0} />
      {subagent && <Ending subagent={subagent} />}
      {subagent && <ChildUsage subagent={subagent} />}
      {parent && (
        <div className="delegation-actions" {...{ [COPY_SKIP]: true }}>
          <Button type="button" size="xs" variant="outline" className="pointer-coarse:min-h-11" {...{ [OPENS_CHILD]: subagentId }} onClick={() => openChild(parent.sessionId, subagentId)}>
            {OPEN_CONVERSATION}
          </Button>
          <BackgroundChild sessionId={parent.sessionId} subagentId={subagentId} size="xs" className="pointer-coarse:min-h-11" say={setSaid} />
          {cameBack && (
            <span className="self-center text-xs text-muted-foreground" data-testid="guidance-came-back">
              {GUIDANCE_CAME_BACK}
            </span>
          )}
        </div>
      )}
      {said && (
        <p role="alert" className="delegation-error">
          {said}
        </p>
      )}
    </ChildFrame>
  )
})
