import { ArrowUpRightIcon, BotIcon, BracesIcon, BrainIcon, ChevronRightIcon, SquareIcon, type LucideIcon } from "lucide-react"
import { createContext, memo, useContext, useMemo, useReducer, useState, type ComponentProps, type ReactNode } from "react"

import { rowElapsed } from "@/chat/clock"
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
import { callBadge, Qualifier, StateSlot } from "#web/chat/tools/header"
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
import { Tabs, TabsContent, TabsList, TabsTrigger } from "#web/components/ui/tabs"
import { cn } from "#web/lib/utils"
import { openChildOf, returnedOf, useApp } from "@/store"

import { childSessionOf } from "@/chat/children/session"
import { NO_PREFILL, shownWait } from "@/chat/prefill"
import { useWaitText } from "#web/status/request-wait"
import { ParentContext, useDelegatedAt, useParent, useStanding, useSubagent } from "./source"
import { childEnding, DELEGATING_TOOL, type Standing } from "@/chat/children/standing"
import { BRIEF, CHILD_DETAILS, earlierSteps, ENDINGS, OPEN_CONVERSATION, OUTPUT_SCHEMA, returnsText, STRUCTURED, STRUCTURED_OUTPUT, SUBAGENT } from "@/chat/children/words"
import "./children.css"

/** How many of a child's latest steps its card lists; the rest it counts. */
export const SHOWN_STEPS = 10
/** How deep the card lists the steps of children its child started. */
export const NESTED_DEPTH = 2
/** Names the button that opened a child's conversation, for focus to return to. */
export const OPENS_CHILD = "data-opens-child"
/** How many of the latest lines of a result its card shows while the child writes it. */
export const RETURNING_LINES = 8
const JSON_LANGUAGE = "json"
const ACTIVITY = "Activity"
const RESULTS = "Results"
const TABS = [ACTIVITY, BRIEF, CHILD_DETAILS, RESULTS]
const NO_CALLS: readonly NestedCall[] = []
const ReleaseHeight = createContext<() => void>(() => {})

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
  return <span className="tool-clock">{subagent.state === "working" || subagent.durationMs === undefined ? "" : rowElapsed(subagent.durationMs)}</span>
}

export function StandingIcons({ standing }: { standing: Standing }) {
  const { execution, word, tone } = standing
  return <StateSlot icon={BotIcon} kind={SUBAGENT} state={{ execution, label: word, problem: tone === "warning", override: execution === "cancelling" ? SquareIcon : undefined }} />
}

/** One step of a child as a line of its card, a call's header in `parts`,
 * with what goes under it. A `stateless` step draws no state. */
function StepRow({ parts, icon, stateless = false, children, calls, place }: { parts: HeaderParts; icon: LucideIcon; stateless?: boolean; children?: ReactNode; calls: readonly NestedCall[]; place: StepPlace }) {
  const [open, setOpen] = useState(false)
  const release = useContext(ReleaseHeight)
  const foldable = calls.length > 0
  const Header = foldable ? "button" : "div"
  const failed = calls.filter(call => call.execution === "failed").length
  const running = stateless ? 0 : calls.filter(call => call.execution === "running").length
  return (
    <li data-testid="delegation-step" data-status={parts.execution} data-displaced={stateless || undefined}>
      <Header className="tool-header delegation-step" data-tone={parts.tone ?? undefined}
        type={foldable ? "button" : undefined} aria-expanded={foldable ? open : undefined}
        onClick={foldable ? () => { if (open) release(); setOpen(!open) } : undefined}>
        <StateSlot icon={icon} state={stateless ? undefined : callBadge(parts)} />
        <span className="tool-verb">{parts.verb}</span>
        <span className={cn("tool-target", parts.literal && "font-mono")} title={parts.target}>{parts.target}</span>
        {parts.qualifier && <Qualifier text={parts.qualifier} hidden={parts.qualifier === parts.state} />}
        {parts.chips.map((chip) => (
          <span key={chip} className="tool-chip" data-chip={chip} title={EARLY_NOTE}>
            {PROVENANCE_LABELS[chip]}
          </span>
        ))}
        {foldable && <>
          <span className="shrink-0 text-muted-foreground">{calls.length} {calls.length === 1 ? "call" : "calls"}</span>
          {running > 0 && <span className="shrink-0">{running} running</span>}
          {failed > 0 && <span className="shrink-0 text-destructive">{failed} failed</span>}
          <ChevronRightIcon aria-hidden className={cn("size-3.5 shrink-0", open && "rotate-90")} />
        </>}
      </Header>
      {open && <NestedSteps calls={calls} place={place} />}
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
        <StateSlot icon={phase.kind === "thought" ? BrainIcon : undefined} state={phase.now ? { execution: "running", label: STATE_LABELS.running } : undefined} />
        <span className="tool-verb">{phase.verb}</span>
        <span className="tool-target" title={phase.target}>{phase.target}</span>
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
      {calls.map((call, index) => <NestedStep key={call.ranBy?.id ?? index} call={call} place={place} />)}
    </ol>
  )
}

/** A call a batch or snippet made, with the calls it ran in turn and the steps of a child it started. */
const NestedStep = memo(function NestedStep({ call, place }: { call: NestedCall; place: StepPlace }) {
  const parts = useMemo(() => nestedHeader(call, parsedOutput(call.output)), [call])
  const calls = useMemo(() => innerCalls(call), [call])
  return (
    <StepRow parts={parts} icon={toolIcons[toolEntry(null, call.tool).icon]} calls={calls} place={place}>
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
    <StepRow parts={shown} icon={toolIcons[toolEntry(call.structured?.card?.family, call.toolName).icon]} stateless={displaced} calls={calls} place={place}>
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
  return (
    <>
      <StepList keys={keys} depth={depth} step={(key) => <Step key={key} id={key} current={key === current} place={place} />} />
      <WaitStep subagentId={subagentId} depth={depth} />
    </>
  )
}

/** What the child's request waits for while it has no output, as the step the child is in. `idle` stands in while there is nothing to say of it. */
function WaitStep({ subagentId, depth, idle = null }: { subagentId: string; depth: number; idle?: ReactNode }) {
  const waiting = useWaitText(useParent((session) => shownWait(session?.childPrefill[subagentId] ?? NO_PREFILL)))
  if (waiting === null) return idle
  return (
    <ol className="delegation-steps" data-depth={depth}>
      <li data-testid="delegation-wait" data-now>
        <div className="tool-header delegation-step">
          <StateSlot state={{ execution: "running", label: STATE_LABELS.running }} />
          <span className="tool-target">{waiting}</span>
        </div>
      </li>
    </ol>
  )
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

function Ending({ ending }: { ending: ReturnType<typeof childEnding> }) {
  if (!ending?.text) return null
  return (
    <div className="delegation-ending" data-testid="delegation-ending" data-ending={ending.title}>
      {ending.title === ENDINGS.update && <span className="text-xs text-muted-foreground">{ending.title}</span>}
      <Markdown text={ending.text} />
    </div>
  )
}

function ChildMeta({ subagent, schema }: { subagent: Subagent; schema: ReturnType<typeof outputSchemaOf> }) {
  const steps = useParent((session) => historyOf(session?.childConversations[subagent.id]?.shown).calls)
  const totals = useParent((session) => session?.childConversations[subagent.id]?.live.totals)
  const facts = [...childFacts(subagent, steps).slice(1), ...childUsage(subagent, totals)]
  const fields = schema && schemaFields(schema)
  return (
    <>
      <Facts facts={facts} />
      {schema ? (
        <div className="delegation-schema" data-testid="output-schema">
          <div className="delegation-summary">
            <StructuredBadge />
            {fields && <p className="delegation-returns font-mono" data-testid="delegation-returns">{returnsText(fields)}</p>}
          </div>
          <span className="text-xs text-muted-foreground">{OUTPUT_SCHEMA}</span>
          <JsonTree value={schema} opened />
        </div>
      ) : !facts.some(Boolean) && <p className="delegation-empty">No details available.</p>}
    </>
  )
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
function OpenConversation({ sessionId, subagentId, label }: { sessionId: string; subagentId: string; label: string }) {
  const openChild = useApp((state) => state.openChild)
  return (
    <button type="button" className="delegation-label delegation-open" aria-label={OPEN_CONVERSATION} aria-description={label} title={`${OPEN_CONVERSATION}: ${label}`} {...{ [OPENS_CHILD]: subagentId }} onClick={() => openChild(sessionId, subagentId)}>
      <span>{label}</span>
      <ArrowUpRightIcon className="tool-icon" aria-hidden />
    </button>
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
function Returning({ call, ending, working }: { call: ToolCallState | undefined; ending: ReturnType<typeof childEnding>; working: boolean }) {
  const tail = call ? returningTail(call, RETURNING_LINES) : null
  if (!tail && !ending?.text) return <p className="delegation-empty">{working ? "No results yet." : "No results returned."}</p>
  return (
    <>
      <Ending ending={ending} />
      {tail && (
        <div className="delegation-returning" data-testid="delegation-returning">
          <Streaming value={call?.execution === "drafting"}>
            <CodeBlock text={tail} language={JSON_LANGUAGE} />
          </Streaming>
        </div>
      )}
    </>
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

export const DelegationCard = memo(function DelegationCard({ subagentId, item }: { subagentId: string; item?: ToolItem }) {
  const parent = useContext(ParentContext)
  const subagent = useSubagent(subagentId)
  const standing = useStanding(subagentId)
  const shown = useApp((state) => parent !== null && openChildOf(state, parent.sessionId) === subagentId)
  const cameBack = useApp((state) => parent !== null && !!returnedOf(state, parent.sessionId, subagentId)?.length)
  const working = subagent === undefined || subagent.state === "working"
  const [inspection, setInspection] = useState<string>()
  const tab = inspection ?? (working ? ACTIVITY : RESULTS)
  const count = useParent((session) => historyOf(session?.childConversations[subagentId]?.shown).keys.length)
  const [collapses, release] = useReducer(value => value + 1, 0)
  const held = useHeldHeight(working, count + collapses)
  const label = subagent?.label || subagentId
  const details = item ? toolDetails(item.call, item.id) : { facts: [] }
  const menu = useRowDetailsKey(details, !!item)
  const [said, say] = useState<string | null>(null)
  const { actions, confirm } = useChildMenu({ sessionId: parent?.sessionId, id: subagentId, kind: "subagent", active: working && !subagent?.stopping }, say)
  const lastCall = useLastCall(subagentId)
  const activity = useActivity(tab === ACTIVITY ? undefined : lastCall, subagent)
  const ending = subagent ? childEnding(subagent) : null
  const blocked = ending?.title === ENDINGS.blocked
  return (
    <ChildFrame {...(item ? menu.row : {})} data-testid="delegation-card" data-tool={item?.call.toolName ?? undefined} data-status={item?.call.execution} data-state={subagent?.state ?? "working"} data-standing={standing.word} data-child={subagentId} aria-current={shown || undefined} tone={standing.tone} head={
      <>
        <StandingIcons standing={standing} />
        {parent ? <OpenConversation sessionId={parent.sessionId} subagentId={subagentId} label={label} /> : <span className="delegation-label">{label}</span>}
        <div className="delegation-standing">
          <StatusPill size="sm" tone={standingTone(standing, subagent?.state ?? "working")} aria-hidden label={standing.word} data-testid="delegation-status" />
          {subagent && <ChildTime subagent={subagent} />}
        </div>
        {item ? (
          <ChatRowMenu rowKey={item.key} {...details} label={label} placement="trailing" actions={actions} testId={CHILD_MENU} {...menu.control} />
        ) : (
          actions.length > 0 && <RowMenu label={childMenuLabel(label)} actions={actions} testId={CHILD_MENU} />
        )}
      </>
    }>
      <div className="delegation-progress">
        {activity && <Activity text={activity} />}
        {subagent?.model && <span className="delegation-model" title={subagent.model}>{subagent.model}</span>}
        {item && <DecisionChips decisions={headerDecisions(item)} />}
      </div>
      {cameBack && <span className="px-1.5 text-xs text-muted-foreground" data-testid="guidance-came-back">{GUIDANCE_CAME_BACK}</span>}
      {subagent?.error && <p className="delegation-error" data-testid="delegation-error">{subagent.error}</p>}
      {said && <p role="alert" className="delegation-error">{said}</p>}
      {blocked && tab !== RESULTS && <Ending ending={ending} />}
      <Tabs className="delegation-tabs" value={tab} onValueChange={(next) => setInspection(working && next === ACTIVITY ? undefined : next)}>
        <TabsList variant="line" aria-label={label} {...{ [COPY_SKIP]: true }}>
          {TABS.map((name) => <TabsTrigger key={name} value={name}>{name}</TabsTrigger>)}
        </TabsList>
        <TabsContent value={ACTIVITY}>
          {count > 0 ? <div ref={held}><ReleaseHeight value={release}><Steps subagentId={subagentId} depth={0} /></ReleaseHeight></div> : <WaitStep subagentId={subagentId} depth={0} idle={<p className="delegation-empty">{working ? "No steps yet." : "No steps recorded."}</p>} />}
        </TabsContent>
        <TabsContent value={BRIEF}>
          {subagent?.prompt ? <Markdown text={subagent.prompt} /> : <p className="delegation-empty">No brief available.</p>}
        </TabsContent>
        <TabsContent value={CHILD_DETAILS}>
          {subagent ? <ChildMeta subagent={subagent} schema={item ? outputSchemaOf(item.call) : null} /> : <p className="delegation-empty">No details available.</p>}
        </TabsContent>
        <TabsContent value={RESULTS}>
          <Returning call={working ? lastCall : undefined} ending={ending} working={working} />
        </TabsContent>
      </Tabs>
      {confirm}
    </ChildFrame>
  )
})
