import { BotIcon, BracesIcon, BrainIcon, MessagesSquareIcon, SquareIcon, type LucideIcon } from "lucide-react"
import { memo, useContext, useMemo, useState, type ComponentProps, type ReactNode } from "react"

import { formatElapsed } from "@/chat/clock"
import { Clock } from "#web/chat/clock-leaf"
import { CodeBlock } from "#web/chat/code-block"
import { Streaming } from "@/chat/streaming"
import { JsonTree } from "#web/chat/tools/bodies/json-tree"
import { outputSchemaOf, returningTail, schemaFields } from "@/chat/tools/output-schema"
import { Markdown } from "#web/chat/markdown"
import { useRowDetailsKey } from "#web/chat/row-details"
import { ChatRowMenu } from "#web/chat/row-menu"
import { COPY_SKIP } from "#web/chat/selection-markdown"
import { CHILD_MENU, childMenuLabel, useChildMenu } from "#web/chat/subagent-card"
import { measureHeader, STICKY_HEADER, STICKY_SCOPE } from "#web/chat/sticky"
import { Details } from "#web/chat/tools/bodies/kit"
import { Qualifier, StateSlot } from "#web/chat/tools/header"
import { useHeldHeight } from "#web/chat/tools/held-height"
import { EARLY_NOTE, headerOf, PROVENANCE_LABELS, STATE_LABELS, toolDetails, type HeaderParts } from "@/chat/tools/model"
import { innerCalls, nestedHeader, parsedOutput, rowCalls, type NestedCall } from "@/chat/tools/nested"
import { runsCalls } from "@/chat/child-calls"
import { Nest, useNestingDepth } from "#web/chat/tools/nesting"
import { toolIcons } from "#web/chat/tools/icons"
import { toolEntry } from "@/chat/tools/registry"
import { headerDecisions } from "@/chat/decisions"
import { DecisionChips } from "#web/chat/tools/decisions"
import { childFacts, childUsage } from "@/chat/children/facts"
import { currentStep, displacedHeader, historyOf, isDisplaced, phaseOf, samePhase, type Phase } from "@/chat/children/history"
import type { Subagent, ToolCallState, ToolItem } from "@/chat/types"
import { GUIDANCE_CAME_BACK } from "@/composer/task-lanes"
import { RowMenu } from "#web/components/surfaces/list-card"
import { StatusPill, stateTone, type PillTone } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { cn } from "#web/lib/utils"
import { openChildOf, returnedOf, useApp } from "@/store"

import { childSessionOf } from "@/chat/children/session"
import { ParentContext, useDelegatedAt, useParent, useStanding, useSubagent } from "./source"
import { childEnding, DELEGATING_TOOL, type Standing } from "@/chat/children/standing"
import { BRIEF, CHILD_DETAILS, earlierSteps, ENDINGS, OPEN_CONVERSATION, OUTPUT_SCHEMA, returnsText, STRUCTURED, STRUCTURED_OUTPUT, SUBAGENT } from "@/chat/children/words"
import "./children.css"

/** How many of a child's latest steps its card lists; the rest it counts. */
export const SHOWN_STEPS = 6
/** How deep the card lists the steps of children its child started. */
export const NESTED_DEPTH = 2
/** Names the button that opened a child's conversation, for focus to return to. */
export const OPENS_CHILD = "data-opens-child"
/** How many of the latest lines of a result its card shows while the child writes it. */
export const RETURNING_LINES = 8
const JSON_LANGUAGE = "json"
const NO_CALLS: readonly NestedCall[] = []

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
  const steps = useParent((session) => historyOf(session?.childConversations[subagent.id]?.shown).calls)
  return <Facts facts={childFacts(subagent, steps)} />
}

/** What the child has used: its tokens, and what they cost where priced. */
export function ChildUsage({ subagent }: { subagent: Subagent }) {
  const totals = useParent((session) => session?.childConversations[subagent.id]?.live.totals)
  return <Facts facts={childUsage(subagent, totals)} />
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

/** One step of a child as a line of its card, a call's header in `parts`,
 * with what goes under it. A `stateless` step draws no state. */
function StepRow({ parts, icon: Icon, stateless = false, children }: { parts: HeaderParts; icon: LucideIcon; stateless?: boolean; children?: ReactNode }) {
  return (
    <li data-testid="delegation-step" data-status={parts.execution} data-displaced={stateless || undefined}>
      <div className="tool-header delegation-step" data-tone={parts.tone ?? undefined}>
        {stateless ? <span className="tool-state" aria-hidden /> : <StateSlot execution={parts.execution} label={parts.state} problem={parts.problem !== null} abandoned={parts.abandoned} />}
        <Icon className="tool-icon" aria-hidden />
        <span className="tool-verb">{parts.verb}</span>
        <span className={cn("tool-target", parts.literal && "font-mono")} title={parts.target}>{parts.target}</span>
        {parts.qualifier && <Qualifier text={parts.qualifier} hidden={parts.qualifier === parts.state} />}
        {parts.chips.map((chip) => (
          <span key={chip} className="tool-chip" data-chip={chip} title={EARLY_NOTE}>
            {PROVENANCE_LABELS[chip]}
          </span>
        ))}
        <span className="tool-clock" aria-hidden />
      </div>
      {children}
    </li>
  )
}

/** A phase of a child that is not a call, in the columns of its calls: the
 * spinner only while the child is in it, and an icon only for a thought, as in the TUI. */
function PhaseLine({ phase }: { phase: Phase }) {
  return (
    <li data-testid="delegation-step" data-phase={phase.kind} data-now={phase.now || undefined}>
      <div className="tool-header delegation-step">
        {phase.now ? <StateSlot execution="running" label={STATE_LABELS.running} /> : <span className="tool-state" aria-hidden />}
        {phase.kind === "thought" ? <BrainIcon className="tool-icon" aria-hidden /> : <span className="tool-icon" aria-hidden />}
        <span className="tool-verb">{phase.verb}</span>
        <span className="tool-target" title={phase.target}>{phase.target}</span>
        <span className="tool-clock" aria-hidden />
      </div>
    </li>
  )
}

/** The latest of a child's steps `keys` names, each a line `step` draws, and how many came before them. */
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

/** Where a step of a child stands: the child, the session that shows its calls, and how deep its card nests it. */
interface StepPlace {
  subagentId: string
  callSession: string | undefined
  depth: number
}

/** The steps of the child the delegating call `callId` of `place` started, as deep as the card goes. */
function DelegatedSteps({ place, callId }: { place: StepPlace; callId: string }) {
  const nested = useDelegatedAt(callId, place.callSession)
  return nested !== undefined && nested !== place.subagentId && place.depth < NESTED_DEPTH ? <Steps subagentId={nested} depth={place.depth + 1} /> : null
}

/** The calls a batch or snippet ran, each with its own state, under the step that ran them. */
function NestedSteps({ calls, place }: { calls: readonly NestedCall[]; place: StepPlace }) {
  if (calls.length === 0) return null
  return (
    <ol className="delegation-steps" data-calls>
      {calls.map((call, index) => <NestedStep key={index} call={call} place={place} />)}
    </ol>
  )
}

/** A call a batch or snippet made, with the calls it ran in turn and the steps of a child it started. */
const NestedStep = memo(function NestedStep({ call, place }: { call: NestedCall; place: StepPlace }) {
  const parts = useMemo(() => nestedHeader(call, parsedOutput(call.output)), [call])
  const calls = useMemo(() => innerCalls(call), [call])
  return (
    <StepRow parts={parts} icon={toolIcons[toolEntry(null, call.tool).icon]}>
      <NestedSteps calls={calls} place={place} />
      {call.tool === DELEGATING_TOOL && call.ranBy && <DelegatedSteps place={place} callId={call.ranBy.id} />}
    </StepRow>
  )
})

/** A call of a child, in the past where a later step took its place, with
 * the calls it ran where it runs calls, and the steps of a child it started. */
function CallStep({ item, current, place }: { item: ToolItem; current: boolean; place: StepPlace }) {
  const { call } = item
  const parts = useMemo(() => headerOf(call), [call])
  const displaced = isDisplaced(call, parts, current)
  const shown = useMemo(() => (displaced ? displacedHeader(call, parts) : parts), [displaced, call, parts])
  const runs = runsCalls(call)
  const calls = useMemo(() => (runs ? rowCalls(item) : NO_CALLS), [runs, item])
  return (
    <StepRow parts={shown} icon={toolIcons[toolEntry(call.structured?.card?.family, call.toolName).icon]} stateless={displaced}>
      <NestedSteps calls={calls} place={place} />
      {call.toolName === DELEGATING_TOOL && <DelegatedSteps place={place} callId={item.id} />}
    </StepRow>
  )
}

/** A thought, reply or compaction of the child `subagentId`, in the present only where it is the step the child is in. */
function PhaseStep({ subagentId, id, current }: { subagentId: string; id: string; current: boolean }) {
  const phase = useParent((session) => {
    const shown = session?.childConversations[subagentId]?.shown
    return shown === undefined ? null : phaseOf(shown, id, current)
  }, samePhase)
  return phase && <PhaseLine phase={phase} />
}

const Step = memo(function Step({ id, current, place }: { id: string; current: boolean; place: StepPlace }) {
  const call = useParent((session) => {
    const item = session?.childConversations[place.subagentId]?.shown.entities[id]
    return item?.type === "tool" ? item : undefined
  })
  return call ? <CallStep item={call} current={current} place={place} /> : <PhaseStep subagentId={place.subagentId} id={id} current={current} />
})

/** The latest steps of the child `subagentId` as the TUI's history draws
 * them: each call with the calls it ran and the steps of any child it
 * started, each thought, reply and compaction, and the one it is in now last. */
function Steps({ subagentId, depth }: { subagentId: string; depth: number }) {
  const keys = useParent((session) => historyOf(session?.childConversations[subagentId]?.shown).keys)
  const current = useParent((session) => currentStep(session?.childConversations[subagentId]?.shown, (session?.subagents.find((row) => row.id === subagentId)?.state ?? "working") === "working"))
  const callSession = useParent((session) => (session === undefined ? undefined : childSessionOf(session, subagentId)))
  const place = useMemo(() => ({ subagentId, callSession, depth }), [subagentId, callSession, depth])
  return <StepList keys={keys} depth={depth} step={(key) => <Step key={key} id={key} current={key === current} place={place} />} />
}

/** The frame every card of work done apart shares, a delegation's and a
 * background task's: its `head` line, then what it holds one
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
 * blocker, a report it sent, or what it had when it failed. A blocker is open. */
export function Ending({ subagent }: { subagent: Subagent }) {
  const ending = childEnding(subagent)
  if (!ending?.text) return null
  return (
    <div className="delegation-ending" data-testid="delegation-ending" data-ending={ending.title}>
      <Details title={ending.title} open={ending.title === ENDINGS.blocked}>
        <Markdown text={ending.text} />
      </Details>
    </div>
  )
}

/** What the child runs on and what it used, as one line. */
export function ChildMeta({ subagent }: { subagent: Subagent }) {
  const steps = useParent((session) => historyOf(session?.childConversations[subagent.id]?.shown).calls)
  const totals = useParent((session) => session?.childConversations[subagent.id]?.live.totals)
  return <Facts facts={[...childFacts(subagent, steps), ...childUsage(subagent, totals)]} />
}

/** The tone of the pill that says how a child stands, from its `state` unless it waits, was blocked or failed. */
export function standingTone(standing: Standing, state: string): PillTone {
  if (standing.tone === "failed") return "error"
  return standing.tone === null ? stateTone(state) : "warn"
}

/** A call of a child as one line of what it does. */
export function stepText(call: ToolCallState): string {
  const { verb, target } = headerOf(call)
  return target ? `${verb} ${target}` : verb
}

/** The head of a card of work done apart: its kind's icon, what it is, and how it stands. */
export function CardTitle({ icon: Icon, kind, label, mono = false, status, tone, live }: { icon: LucideIcon; kind: string; label: string; mono?: boolean; status: string; tone: PillTone; live: boolean }) {
  return (
    <>
      <Icon className="tool-icon" role="img" aria-label={kind} />
      <span className={cn("tool-target delegation-label", mono && "font-mono font-normal")} title={label}>{label}</span>
      <StatusPill size="sm" tone={tone} live={live} label={status} className="shrink-0" data-testid="delegation-status" />
    </>
  )
}

/** The one line a card says of what its work does now. */
export function Activity({ text, mono = false }: { text: string; mono?: boolean }) {
  return <span className={cn("delegation-activity", mono && "font-mono")} title={text} data-testid="delegation-activity">{text}</span>
}

/** The lines under a card's head: its `line`, what it does now or what it
 * used, and the way into it; then how it failed and what its menu's last
 * action said went wrong. */
export function ChildSummary({ line, error, said, children }: { line: ReactNode; error?: string | null; said: string | null; children: ReactNode }) {
  return (
    <>
      <div className="delegation-summary">
        {line}
        <div className="delegation-actions" {...{ [COPY_SKIP]: true }}>{children}</div>
      </div>
      {error && <p className="delegation-error" data-testid="delegation-error">{error}</p>}
      {said && <p role="alert" className="delegation-error">{said}</p>}
    </>
  )
}

/** The way from a child's card to its conversation. */
export function OpenConversation({ sessionId, subagentId }: { sessionId: string; subagentId: string }) {
  const openChild = useApp((state) => state.openChild)
  return (
    <Button type="button" size="xs" variant="outline" className="pointer-coarse:min-h-11" {...{ [OPENS_CHILD]: subagentId }} onClick={() => openChild(sessionId, subagentId)}>
      <MessagesSquareIcon aria-hidden />
      {OPEN_CONVERSATION}
    </Button>
  )
}

/** What a child's card folds under Details, `steps` after its brief and the
 * `schema` its result follows, and `children` before what it runs on, unless
 * its summary says that. A blocker stays open above the fold. */
export function ChildDetails({ subagent, schema, steps, meta, children }: { subagent: Subagent; schema?: Record<string, unknown> | null; steps: ReactNode; meta: boolean; children?: ReactNode }) {
  const blocked = subagent.state === "completed" && subagent.blocked === true
  return (
    <>
      {blocked && <Ending subagent={subagent} />}
      <Details title={CHILD_DETAILS}>
        {subagent.prompt && (
          <div className="delegation-brief">
            <Details title={BRIEF}>
              <Markdown text={subagent.prompt} />
            </Details>
          </div>
        )}
        {schema && (
          <div className="delegation-brief" data-testid="output-schema">
            <Details title={OUTPUT_SCHEMA}>
              <JsonTree value={schema} opened />
            </Details>
          </div>
        )}
        {steps}
        {!blocked && <Ending subagent={subagent} />}
        {children}
        {meta && <ChildMeta subagent={subagent} />}
      </Details>
    </>
  )
}

/** The latest call of the child `subagentId`. */
function useLastCall(subagentId: string): ToolCallState | undefined {
  return useParent((session) => {
    const shown = session?.childConversations[subagentId]?.shown
    const item = shown?.entities[historyOf(shown).lastCall ?? ""]
    return item?.type === "tool" ? item.call : undefined
  })
}

/** What the child does now, while it works: what it says it does, else its latest `call`. */
function useActivity(call: ToolCallState | undefined, subagent: Subagent | undefined): string | null {
  const working = subagent === undefined || subagent.state === "working"
  const said = subagent?.activity
  return useMemo(() => (working ? said || (call === undefined ? null : stepText(call)) : null), [working, said, call])
}

/** The result the child's latest `call` returns, its last lines as they arrive, while that call is open. */
function Returning({ call }: { call: ToolCallState | undefined }) {
  const tail = call ? returningTail(call, RETURNING_LINES) : null
  if (!tail) return null
  return (
    <div className="delegation-returning" data-testid="delegation-returning">
      <Streaming value={call?.execution === "drafting"}>
        <CodeBlock text={tail} language={JSON_LANGUAGE} />
      </Streaming>
    </div>
  )
}

/** The badge of a child asked to return its result in a set shape. */
function StructuredBadge() {
  return (
    <span className="tool-chip" data-chip={STRUCTURED} title={STRUCTURED_OUTPUT}>
      <BracesIcon className="size-3" aria-hidden />
      {STRUCTURED}
    </span>
  )
}

/** A child's summary line: what it does now, else what it runs on and used. */
export function SummaryLine({ subagent, activity }: { subagent: Subagent | undefined; activity: string | null }) {
  if (activity !== null) return <Activity text={activity} />
  return subagent ? <ChildMeta subagent={subagent} /> : null
}

/** A child the parent's call started, in place of that call: how it stands,
 * what it does now and the way to its conversation, how it failed, then the
 * rest folded under Details. Its menu is the call's own, led by stopping the
 * child or moving it to the background. While it runs, the card never gets
 * shorter. */
export const DelegationCard = memo(function DelegationCard({ subagentId, item }: { subagentId: string; item?: ToolItem }) {
  const parent = useContext(ParentContext)
  const subagent = useSubagent(subagentId)
  const standing = useStanding(subagentId)
  const shown = useApp((state) => parent !== null && openChildOf(state, parent.sessionId) === subagentId)
  const cameBack = useApp((state) => parent !== null && !!returnedOf(state, parent.sessionId, subagentId)?.length)
  const working = subagent === undefined || subagent.state === "working"
  const held = useHeldHeight(working)
  const label = subagent?.label || subagentId
  const details = item ? toolDetails(item.call, item.id) : { facts: [] }
  const menu = useRowDetailsKey(details, !!item)
  const [said, say] = useState<string | null>(null)
  const { actions, confirm } = useChildMenu({ sessionId: parent?.sessionId, id: subagentId, kind: "subagent", active: working && !subagent?.stopping }, say)
  const lastCall = useLastCall(subagentId)
  const activity = useActivity(lastCall, subagent)
  const schema = item ? outputSchemaOf(item.call) : null
  const fields = schema && schemaFields(schema)
  return (
    <ChildFrame {...(item ? menu.row : {})} ref={held} data-testid="delegation-card" data-tool={item?.call.toolName ?? undefined} data-status={item?.call.execution} data-state={subagent?.state ?? "working"} data-standing={standing.word} data-child={subagentId} aria-current={shown || undefined} tone={standing.tone} head={
      <>
        <CardTitle icon={BotIcon} kind={SUBAGENT} label={label} status={standing.word} tone={standingTone(standing, subagent?.state ?? "working")} live={standing.execution === "running"} />
        {schema && <StructuredBadge />}
        {item && <DecisionChips decisions={headerDecisions(item)} />}
        {subagent && <ChildTime subagent={subagent} />}
        {item ? (
          <ChatRowMenu rowKey={item.key} {...details} label={label} placement="trailing" actions={actions} testId={CHILD_MENU} {...menu.control} />
        ) : (
          actions.length > 0 && <RowMenu label={childMenuLabel(label)} actions={actions} testId={CHILD_MENU} />
        )}
      </>
    }>
      <ChildSummary line={<SummaryLine subagent={subagent} activity={activity} />} error={subagent?.error} said={said}>
        {cameBack && (
          <span className="self-center text-xs text-muted-foreground" data-testid="guidance-came-back">
            {GUIDANCE_CAME_BACK}
          </span>
        )}
        {parent && <OpenConversation sessionId={parent.sessionId} subagentId={subagentId} />}
      </ChildSummary>
      {working && <Returning call={lastCall} />}
      {fields && <p className="delegation-returns font-mono" data-testid="delegation-returns">{returnsText(fields)}</p>}
      {subagent && <ChildDetails subagent={subagent} schema={schema} steps={<Steps subagentId={subagentId} depth={0} />} meta={activity !== null} />}
      {confirm}
    </ChildFrame>
  )
})
