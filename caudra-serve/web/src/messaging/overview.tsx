import { useState, type ReactNode } from "react"
import { cn } from "cn"
import { ActivityIcon, BotIcon, ChevronRightIcon, CircleAlertIcon, HashIcon, InboxIcon, ListChecksIcon, MailIcon, RadioIcon, ServerIcon, UsersIcon, type LucideIcon } from "lucide-react"

import { EmptyState } from "#web/components/surfaces/empty-state"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill, type PillTone } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { useNow } from "#web/hooks/use-now"
import { recipients as listRecipients, type Recipient } from "#web/messaging/memberships"
import { useReadNames, type MessagingProps } from "#web/messaging/model"
import { stateOf } from "#web/messaging/participants"
import { useDivided } from "#web/messaging/space-field"
import { relativeTime } from "@/apps/text"
import type { InboxSummary, ItemKind } from "@/inbox/api"
import { summaryCount, type ActionKind } from "@/inbox/model"
import { useApp } from "@/store"
import type { InboxListing } from "@/store/inbox"
import type { Activity, Machine, Participant, Snapshot } from "@/store/messaging"

export const NEEDS_YOU = "Needs you"
export const NOTHING_WAITS = "Nothing waits on you."
export const TO_REVIEW = "To review"
export const REVIEWS = "Held messages, approvals, commissions and paused work"
export const REVIEWS_AND_BUDGETS = "Spent budgets, held messages, approvals, commissions and paused work"
export const UNREAD_REPLIES = "Unread replies"
export const NOT_DELIVERED = "Not delivered"
export const FAILED_COMMISSIONS = "Failed commissions"
export const RECENT_TRAFFIC = "Recent traffic"
export const ALL_ACTIVITY = "All activity"
export const NO_TRAFFIC = "No messages yet. What agents send shows here."
export const NO_TRAFFIC_HERE = "No recent message came from this machine."
export const AGENTS = "Agents"
export const NO_AGENTS = "No session or persistent agent uses messaging here yet."
export const cannotWake = (count: number) => `${count} cannot wake now`
export type ParticipantState = ReturnType<typeof stateOf>
/** The states the Participants view filters by, in its order. */
export const PARTICIPANT_STATES: ParticipantState[] = ["Live", "Sleeping", "Paused", "Disabled", "Unreachable"]
const STATE_TONES: Record<ParticipantState, PillTone> = { Live: "muted", Sleeping: "muted", Paused: "warn", Disabled: "muted", Unreachable: "warn" }
const STATE_DETAILS: Record<ParticipantState, string> = {
  Live: "Sessions and agents that take messages now",
  Sleeping: "Persistent agents with no live conversation",
  Paused: "Persistent agents you paused",
  Disabled: "Persistent agents turned off",
  Unreachable: "Persistent agents whose machine is offline, unlinked or without the mail grant",
}
export const ROUTING = "Topics and work"
export const TOPICS_LABEL = "Topics"
export const GROUPS_LABEL = "Work groups"
export const MACHINES = "Machines"
export const THIS_HUB_TAG = "This hub"
export const MAIL_PAUSED = "You paused mail on this hub. It keeps queueing messages, and delivers nothing and wakes no agent until you resume it."
export const OFFLINE = "Offline"
export const NO_MAIL_GRANT = "No mail grant"
export const OFFLINE_DETAIL = "Its sessions cannot send or receive until it reconnects."
export const NO_MAIL_GRANT_DETAIL = "Linked without the mail grant, so its sessions do not use this hub."
export const NO_PARTICIPANTS_DETAIL = "No session there uses messaging now."
/** How many recent messages the overview lists before pointing to Activity. */
export const RECENT_ROWS = 6
/** How many machines the overview lists before it offers the rest. */
export const MACHINE_ROWS = 8
export const showAllMachines = (count: number) => `Show all ${count} machines`
export const inMessaging = (count: number) => `${count} in messaging`
/** Recorded delivery outcomes and work states that say a message did not reach someone. */
export const PROBLEM_STATUSES = ["refused", "rejected", "dropped", "failed"] as const
const WAITING_STATUSES = ["held", "queued", "paused", "pending"]
const PROBLEM_LABELS: Record<(typeof PROBLEM_STATUSES)[number], string> = {
  refused: "Refused deliveries",
  rejected: "Rejected deliveries",
  dropped: "Dropped deliveries",
  failed: "Failed work",
}
/** The inbox kinds the owner decides. */
const DECISION_KINDS: ActionKind[] = ["approval", "budget", "commission", "held", "work_review"]
const FAILED_KINDS: ActionKind[] = ["commission_failed"]
/** The inbox kinds that record mail the hub could not deliver, which no decision clears. */
const PROBLEM_KINDS: ItemKind[] = ["queue_problem", "expired", "dead_lettered"]
const KIND_ICONS: Record<string, LucideIcon> = { direct: MailIcon, topic: HashIcon, broadcast: RadioIcon }
const KIND_LABELS: Record<string, string> = { direct: "direct", topic: "topic", broadcast: "everyone" }

/** A count, and whether more pages wait unread beyond it. */
export type Tally = { count: number; partial: boolean }
/** What waits on the owner's decision, the failed commissions the owner dismisses, and the mail the hub could not
 * deliver, each null while unknown. */
export type InboxCounts = Record<"decisions" | "failed" | "problems", Tally | null>

/** The owner's actions as the hub's summary counts them in full, or else as far as the inbox was read, and the
 * delivery history as far as the inbox was read. */
export function inboxCounts(listing: InboxListing | null, summary: InboxSummary | null): InboxCounts {
  const listed = listing?.kind === "listed" ? listing : null
  const read = (kinds: ItemKind[]): Tally | null => {
    if (listed === null) return null
    const unlisted: Partial<Record<ItemKind, number>> = listed.more
    const count = listed.items.filter((item) => kinds.includes(item.kind)).length + kinds.reduce((sum, kind) => sum + (unlisted[kind] ?? 0), 0)
    return { count, partial: listed.next !== null }
  }
  const counted = (kinds: ActionKind[]): Tally | null => (summary === null ? read(kinds) : { count: kinds.reduce((sum, kind) => sum + summaryCount(summary, kind), 0), partial: false })
  return { decisions: counted(DECISION_KINDS), failed: counted(FAILED_KINDS), problems: read(PROBLEM_KINDS) }
}

/** Everything the owner acts on: decisions and failed commissions together. */
export function actionTally({ decisions, failed }: InboxCounts): Tally | null {
  if (decisions === null || failed === null) return decisions ?? failed
  return { count: decisions.count + failed.count, partial: decisions.partial || failed.partial }
}

/** `tally` as a badge, or null when nothing is counted. */
export const tallyText = (tally: Tally | null) => (tally && tally.count > 0 ? countText(tally.count, tally.partial) : null)

/** `count`, with a plus while more pages wait unread. */
export const countText = (count: number, partial = false) => `${count}${partial ? "+" : ""}`

function statusTone(status: string): PillTone {
  if ((PROBLEM_STATUSES as readonly string[]).includes(status)) return "error"
  return WAITING_STATUSES.includes(status) ? "warn" : "muted"
}

/** How many of `messages` had a delivery or a work item end in each problem status, for the statuses any did. */
export function problemCounts(messages: Activity[]): [status: (typeof PROBLEM_STATUSES)[number], count: number][] {
  return PROBLEM_STATUSES.map((status) => [status, messages.filter((message) => message.statuses.includes(status)).length] as [typeof status, number]).filter(([, count]) => count > 0)
}

/** Whether `node` is in the scope the address names: every machine, or the one it names. */
const inScope = (scope: string | undefined, node: string | null) => scope === undefined || node === scope

/** What the hub can say of a machine: offline, linked without the mail grant, or how many of its sessions use messaging. */
export function machineHealth(machine: Machine, participants: number): { tone: PillTone; label: string | null; detail: string } {
  if (!machine.online) return { tone: "warn", label: OFFLINE, detail: OFFLINE_DETAIL }
  if (!machine.mail) return { tone: "warn", label: NO_MAIL_GRANT, detail: NO_MAIL_GRANT_DETAIL }
  return { tone: "ok", label: null, detail: participants === 0 ? NO_PARTICIPANTS_DETAIL : inMessaging(participants) }
}

function Section({ title, action, children, testId }: { title: string; action?: ReactNode; children: ReactNode; testId: string }) {
  return (
    <section aria-label={title} className="flex min-w-0 flex-col gap-1.5" data-testid={testId}>
      <div className="flex min-h-8 items-center gap-2">
        <h2 className="text-xs font-medium tracking-wide text-muted-foreground uppercase">{title}</h2>
        {action && <div className="ml-auto">{action}</div>}
      </div>
      {children}
    </section>
  )
}

function Rows({ children }: { children: ReactNode }) {
  return <ul className="flex flex-col divide-y rounded-xl border bg-card">{children}</ul>
}

const ICON_TONES: Partial<Record<PillTone, string>> = { warn: "text-amber-600 dark:text-amber-400", error: "text-destructive" }

/** One line of the overview that opens the list it counts. */
function Row({ icon: Icon, label, detail, count, tone = "muted", aside, onOpen, testId }: { icon: LucideIcon; label: ReactNode; detail?: ReactNode; count?: string; tone?: PillTone; aside?: ReactNode; onOpen: () => void; testId: string }) {
  return (
    <li>
      <button
        type="button"
        onClick={onOpen}
        className="group flex min-h-11 w-full items-center gap-3 px-3 py-2 text-left first:rounded-t-xl last:rounded-b-xl hover:bg-accent/60 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring"
        data-testid={testId}
      >
        <Icon aria-hidden className={cn("size-4 shrink-0 text-muted-foreground", ICON_TONES[tone])} />
        <span className="flex min-w-0 flex-1 flex-col">
          <span className="truncate text-sm font-medium">{label}</span>
          {detail && <span className="truncate text-xs text-muted-foreground">{detail}</span>}
        </span>
        {aside}
        {count !== undefined && <span className="text-sm font-semibold tabular-nums">{count}</span>}
        <ChevronRightIcon aria-hidden className="size-4 shrink-0 text-muted-foreground transition-transform group-hover:translate-x-0.5 motion-reduce:transition-none" />
      </button>
    </li>
  )
}

function NeedsYou({ unread, messages, go }: { unread: number; messages: Activity[] } & Pick<MessagingProps, "go">) {
  const summary = useApp((state) => state.inboxSummary)
  const counts = inboxCounts(useApp((state) => state.inboxListing), summary)
  const [decisions, failed, undelivered] = [counts.decisions, counts.failed, counts.problems].map(tallyText)
  const problems = problemCounts(messages)
  const rows = [
    decisions && (
      <Row key="review" icon={InboxIcon} tone="warn" label={TO_REVIEW} detail={summary?.budget ? REVIEWS_AND_BUDGETS : REVIEWS} count={decisions} onOpen={() => go({ view: "inbox" })} testId="overview-review" />
    ),
    failed && (
      <Row key="failed" icon={CircleAlertIcon} tone="error" label={FAILED_COMMISSIONS} detail="Failed or declined, until you dismiss them" count={failed} onOpen={() => go({ view: "inbox", kind: "commission_failed" })} testId="overview-failed" />
    ),
    unread > 0 && <Row key="unread" icon={MailIcon} tone="warn" label={UNREAD_REPLIES} detail="Private replies to what you sent" count={countText(unread)} onOpen={() => go({ view: "inbox", box: "messages" })} testId="overview-unread" />,
    undelivered && (
      <Row key="undelivered" icon={CircleAlertIcon} tone="error" label={NOT_DELIVERED} detail="Delivery history: mail the hub could not deliver" count={undelivered} onOpen={() => go({ view: "inbox" })} testId="overview-undelivered" />
    ),
    ...problems.map(([status, count]) => (
      <Row key={status} icon={ActivityIcon} tone="error" label={PROBLEM_LABELS[status]} detail="In recent traffic" count={countText(count)} onOpen={() => go({ view: "activity", status })} testId={`overview-status-${status}`} />
    )),
  ].filter(Boolean)
  return (
    <Section title={NEEDS_YOU} testId="overview-needs-you">
      {rows.length === 0 ? <EmptyState compact icon={InboxIcon}>{NOTHING_WAITS}</EmptyState> : <Rows>{rows}</Rows>}
    </Section>
  )
}

function Traffic({ messages, all, now, go }: { messages: Activity[]; all: number; now: number } & Pick<MessagingProps, "go">) {
  const read = useReadNames()
  const divided = useDivided()
  const shown = messages.slice(0, RECENT_ROWS)
  const more = (
    <Button variant="ghost" size="sm" className="h-7 text-xs pointer-coarse:min-h-11" onClick={() => go({ view: "activity" })} data-testid="overview-all-activity">
      {ALL_ACTIVITY}
      <ChevronRightIcon />
    </Button>
  )
  return (
    <Section title={RECENT_TRAFFIC} action={all > 0 && more} testId="overview-traffic">
      {shown.length === 0 ? (
        <EmptyState compact icon={ActivityIcon}>{all === 0 ? NO_TRAFFIC : NO_TRAFFIC_HERE}</EmptyState>
      ) : (
        <Rows>
          {shown.map((message) => {
            const attention = message.statuses.filter((status) => statusTone(status) !== "muted").sort((a, b) => Number(statusTone(a) !== "error") - Number(statusTone(b) !== "error"))
            const target = read(message.topic ?? (divided ? message.kind : KIND_LABELS[message.kind]) ?? message.kind)
            return (
              <Row
                key={message.seq}
                icon={KIND_ICONS[message.kind] ?? MailIcon}
                label={
                  <>
                    {message.unread && <span aria-label="Unread" className="mr-1.5 inline-block size-2 rounded-full bg-primary align-middle" />}
                    {message.sender_handle ?? message.sender}
                    <span className="text-muted-foreground"> → </span>
                    {target}
                  </>
                }
                detail={[message.node_label, relativeTime(Math.min(message.created_ms, now), now), message.replies > 0 && `${message.replies} ${message.replies === 1 ? "reply" : "replies"}`].filter(Boolean).join(" · ")}
                aside={attention.slice(0, 2).map((status) => <StatusPill key={status} size="sm" tone={statusTone(status)} label={status.replaceAll("_", " ")} />)}
                onOpen={() => go({ view: "activity", seq: message.seq })}
                testId="overview-message"
              />
            )
          })}
        </Rows>
      )}
    </Section>
  )
}

type StateCount = { state: ParticipantState; count: number; unwakeable: number }

/** How many sessions and persistent agents are in each state the Participants view filters by, in its order. */
export function participantStates(recipients: Recipient[], data: Snapshot): StateCount[] {
  return PARTICIPANT_STATES.map((state): StateCount => {
    const matching = recipients.filter((target) => stateOf(target, data) === state)
    return { state, count: matching.length, unwakeable: matching.filter((target) => target.agent?.wake?.wakeable === false).length }
  }).filter(({ count }) => count > 0)
}

function Agents({ recipients, data, go }: { recipients: Recipient[] } & Pick<MessagingProps, "data" | "go">) {
  const states = participantStates(recipients, data)
  return (
    <Section title={AGENTS} testId="overview-agents">
      {states.length === 0 ? (
        <EmptyState compact icon={UsersIcon}>{NO_AGENTS}</EmptyState>
      ) : (
        <Rows>
          {states.map(({ state, count, unwakeable }) => (
            <Row
              key={state}
              icon={state === "Live" ? UsersIcon : BotIcon}
              tone={STATE_TONES[state]}
              label={state}
              detail={state === "Sleeping" && unwakeable > 0 ? cannotWake(unwakeable) : STATE_DETAILS[state]}
              count={countText(count)}
              onOpen={() => go({ view: "participants", status: state.toLowerCase() })}
              testId={`overview-state-${state.toLowerCase()}`}
            />
          ))}
        </Rows>
      )}
    </Section>
  )
}

function Routing({ data, go }: Pick<MessagingProps, "data" | "go">) {
  const archived = data.topics.filter((topic) => topic.archived).length
  const totals = data.groups.reduce((sum, group) => ({ pending: sum.pending + group.counts.pending, active: sum.active + group.counts.active, failed: sum.failed + group.counts.failed }), { pending: 0, active: 0, failed: 0 })
  const pausedGroups = data.groups.filter((group) => group.paused).length
  const work = [totals.pending > 0 && `${totals.pending} waiting`, totals.active > 0 && `${totals.active} in progress`, totals.failed > 0 && `${totals.failed} failed`, pausedGroups > 0 && `${pausedGroups} paused`].filter(Boolean).join(" · ")
  return (
    <Section title={ROUTING} testId="overview-routing">
      <Rows>
        <Row icon={HashIcon} label={TOPICS_LABEL} detail={archived > 0 ? `${archived} archived` : "Named channels agents post to"} count={countText(data.topics.length - archived)} onOpen={() => go({ view: "topics" })} testId="overview-topics" />
        <Row icon={ListChecksIcon} tone={totals.failed > 0 || pausedGroups > 0 ? "warn" : "muted"} label={GROUPS_LABEL} detail={work || "No work waiting"} count={countText(data.groups.length)} onOpen={() => go({ view: "work" })} testId="overview-groups" />
      </Rows>
    </Section>
  )
}

function Machines({ machines, hub, participants, go }: { machines: Machine[]; hub: string | undefined; participants: Participant[] } & Pick<MessagingProps, "go">) {
  const [all, setAll] = useState(false)
  const using = (machine: Machine) => participants.filter((peer) => peer.node === machine.node).length
  const attention = (machine: Machine) => Number(machine.online && machine.mail)
  const sorted = [...machines].sort((a, b) => Number(b.node === hub) - Number(a.node === hub) || attention(a) - attention(b))
  const shown = all ? sorted : sorted.slice(0, MACHINE_ROWS)
  return (
    <Section title={MACHINES} testId="overview-machines">
      <Rows>
        {shown.map((machine) => {
          const health = machineHealth(machine, using(machine))
          return (
            <Row
              key={machine.node}
              icon={ServerIcon}
              tone={health.label === null ? "muted" : health.tone}
              label={
                <>
                  {machine.machine}
                  {machine.node === hub && <span className="ml-2 text-xs font-normal text-muted-foreground">{THIS_HUB_TAG}</span>}
                </>
              }
              detail={health.detail}
              aside={health.label && <StatusPill size="sm" tone={health.tone} label={health.label} />}
              onOpen={() => go({ view: "participants", node: machine.node })}
              testId="overview-machine"
            />
          )
        })}
      </Rows>
      {sorted.length > shown.length && (
        <Button variant="ghost" size="sm" className="self-start pointer-coarse:min-h-11" onClick={() => setAll(true)} data-testid="overview-all-machines">
          {showAllMachines(sorted.length)}
        </Button>
      )}
    </Section>
  )
}

/** What needs a decision, unread replies and delivery problems first, then recent traffic, who takes part, topics and
 * work, and each machine's health. Every count opens the list it counts, and the address's machine scope narrows all
 * but the inbox's, which the hub keeps for the whole fleet. */
export function Overview({ data, search, go }: MessagingProps) {
  const now = useNow()
  const scope = search.node
  const participants = data.participants.filter((peer) => inScope(scope, peer.node))
  const recipients = listRecipients(data).filter((target) => inScope(scope, target.node))
  const messages = data.activity.items.filter((message) => inScope(scope, message.node))
  return (
    <div className="@container flex flex-col gap-4" data-testid="messaging-overview">
      {data.paused && (
        <Notice tone="warning" data-testid="overview-paused">
          {MAIL_PAUSED}
        </Notice>
      )}
      <div className="grid gap-6 @3xl:grid-cols-[minmax(0,3fr)_minmax(0,2fr)] @3xl:items-start">
        <div className="flex min-w-0 flex-col gap-6">
          <NeedsYou unread={data.unread} messages={messages} go={go} />
          <Traffic messages={messages} all={data.activity.items.length} now={now} go={go} />
        </div>
        <div className="flex min-w-0 flex-col gap-6">
          <Agents recipients={recipients} data={data} go={go} />
          <Routing data={data} go={go} />
          <Machines machines={data.machines.filter((machine) => inScope(scope, machine.node))} hub={data.machines[0]?.node} participants={participants} go={go} />
        </div>
      </div>
    </div>
  )
}
