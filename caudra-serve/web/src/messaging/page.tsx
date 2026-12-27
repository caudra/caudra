import { lazy, Suspense, useLayoutEffect, useRef, useState, type ComponentType, type RefObject } from "react"
import { Link, useRouter, useRouterState } from "@tanstack/react-router"
import { ActivityIcon, HashIcon, InboxIcon, LayoutDashboardIcon, ListChecksIcon, MessagesSquareIcon, RefreshCwIcon, SquarePenIcon, UsersIcon, WaypointsIcon, WebhookIcon, type LucideIcon } from "lucide-react"

import { useShell } from "#web/components/shell"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import { PageHeader } from "#web/fleet/layout"
import { useNow } from "#web/hooks/use-now"
import { InboxReview, useFollowedInbox } from "#web/inbox/inbox-panel"
import { Activity } from "#web/messaging/activity"
import { Compose } from "#web/messaging/compose"
import { recipients, type Recipient } from "#web/messaging/memberships"
import { Messages } from "#web/messaging/messages"
import { useMessaging, type Audience, type MessagingProps, type MessagingSearch } from "#web/messaging/model"
import { actionTally, countText, inboxCounts, Overview, tallyText } from "#web/messaging/overview"
import { Participants } from "#web/messaging/participants"
import { DEFAULT_BOX, INBOX_BOXES, MESSAGING, MESSAGING_PATH, MESSAGING_VIEWS, messagingSearch, nextSearch, SPACE_VIEWS, viewOf, type InboxBox, type MessagingView } from "#web/messaging/search"
import { TopicEditor, Topics } from "#web/messaging/topics"
import { Work } from "#web/messaging/work"
import { MachineMark } from "#web/nodes/machine-mark"
import { PageFoot, ScopedPage, useHeld, useSpacesOf } from "#web/spaces/page-scope"
import { relativeTime } from "@/apps/text"
import { SELF_NODE } from "@/lib/node"
import { ancestors, within } from "@/spaces/model"
import { splitName } from "@/spaces/names"
import { useApp } from "@/store"
import type { Snapshot } from "@/store/messaging"

export const MESSAGING_DETAIL = "What the agents on this hub and its nodes send each other, and what waits on you."
const SPACE_DETAIL = "The agents of this space, the topics they listen to, and what they send each other."
const WEBHOOKS = "Webhooks"
export const MESSAGING_UNAVAILABLE = "Messaging is unavailable on this hub."
export const READING = "Reading messaging…"
export const LOADING_VIEW = "Loading…"
export const ALL_MACHINES = "All machines"
export const THIS_HUB = "This hub"
export const UNLISTED_MACHINE = "Machine not listed"
export const UNLISTED_DETAIL = "The hub lists no machine with this id. It may have been removed or revoked."
export const SCOPE = "Machines shown"
export const VIEWS = "Messaging views"
export const BOXES = "Inbox"
export const COMPOSE = "Compose"
export const NEW_TOPIC = "New topic"
export const REFRESH = "Refresh"
export const RETRY = "Try again"
export const STALE = "Showing what the hub said last."
export const NOT_CURRENT = "Not current"
export const VIEW_LABELS: Record<MessagingView, string> = {
  overview: "Overview",
  inbox: "Inbox",
  participants: "Agents",
  topics: "Topics",
  work: "Work",
  activity: "Activity",
  map: "Map",
}
export const BOX_LABELS: Record<InboxBox, string> = { review: "Needs review", messages: "Messages" }
export const updatedText = (updated: number, now: number) => `Updated ${relativeTime(Math.min(updated, now), now)}`
const VIEW_ICONS: Record<MessagingView, LucideIcon> = {
  overview: LayoutDashboardIcon,
  inbox: InboxIcon,
  participants: UsersIcon,
  topics: HashIcon,
  work: ListChecksIcon,
  activity: ActivityIcon,
  map: WaypointsIcon,
}
/** The scope picker's value for every machine, which no node id takes. */
const ALL = "*"
const TAB_LINK =
  "flex min-h-9 shrink-0 items-center gap-1.5 border-b-2 border-transparent px-2.5 text-sm text-muted-foreground hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11 aria-[current=page]:border-foreground aria-[current=page]:font-medium aria-[current=page]:text-foreground [&_svg]:size-4"
const BADGE = "min-w-5 rounded-full bg-primary px-1.5 text-center text-[0.6875rem] leading-5 font-semibold text-primary-foreground tabular-nums"
const MapView = lazy(() => import("#web/messaging/map").then((module) => ({ default: module.MapView })))
/** Where the page was scrolled at each history entry, so Back finds the list where it was left. */
const scrolled = new Map<string, number>()

/** Needs review from the inbox the quick Inbox shows, or the owner's own conversations. */
function InboxView(props: MessagingProps) {
  const box = props.search.box ?? DEFAULT_BOX
  const counts = inboxCounts(useApp((state) => state.inboxListing), useApp((state) => state.inboxSummary))
  const badges: Record<InboxBox, string | null> = {
    review: tallyText(actionTally(counts)),
    messages: props.data.unread > 0 ? countText(props.data.unread) : null,
  }
  const choose = (value: string) => {
    const chosen = INBOX_BOXES.find((known) => known === value)
    if (chosen) props.go({ box: chosen, seq: undefined, session: undefined, kind: undefined })
  }
  return (
    <div className="flex flex-col gap-4" data-testid="messaging-inbox" data-box={box}>
      <ToggleGroup type="single" aria-label={BOXES} variant="outline" spacing={0} value={box} onValueChange={choose} className="self-start">
        {INBOX_BOXES.map((value) => (
          <ToggleGroupItem key={value} value={value} className="gap-1.5 px-3 text-muted-foreground data-[state=on]:bg-foreground/15 data-[state=on]:text-foreground pointer-coarse:min-h-11" data-testid={`messaging-box-${value}`}>
            {BOX_LABELS[value]}
            {badges[value] && <span className={BADGE}>{badges[value]}</span>}
          </ToggleGroupItem>
        ))}
      </ToggleGroup>
      {box === DEFAULT_BOX ? <InboxReview kind={props.search.kind ?? null} onKind={(kind) => props.go({ kind: kind ?? undefined })} /> : <Messages {...props} />}
    </div>
  )
}

const SHOWN: Record<MessagingView, ComponentType<MessagingProps>> = {
  overview: Overview,
  inbox: InboxView,
  participants: Participants,
  topics: Topics,
  work: Work,
  activity: Activity,
  map: MapView,
}

/** `search` with a node page's `self` read as the hub's own id, the one its lists name it by, which it lists first. */
export function resolvedSearch(search: MessagingSearch, data: Snapshot | null): MessagingSearch {
  const hub = data?.machines[0]?.node
  return search.node === SELF_NODE && hub !== undefined ? { ...search, node: hub } : search
}

/** Which machines the page shows: all of them, the hub's own, or one node's. It narrows what the page lists, never who a
 * message reaches. */
function ScopePicker({ data, node, go }: { data: Snapshot; node: string | undefined; go: MessagingProps["go"] }) {
  const [hub, ...nodes] = data.machines
  const listed = node === undefined || data.machines.some((machine) => machine.node === node)
  return (
    <Select value={node ?? ALL} onValueChange={(value) => go({ node: value === ALL ? undefined : value })}>
      <SelectTrigger aria-label={SCOPE} size="sm" className="min-w-44 pointer-coarse:min-h-11" data-testid="messaging-scope">
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        <SelectItem value={ALL}>{ALL_MACHINES}</SelectItem>
        {hub && <SelectItem value={hub.node}><MachineMark node={SELF_NODE} />{THIS_HUB}</SelectItem>}
        {nodes.map((machine) => (
          <SelectItem key={machine.node} value={machine.node}>
            <MachineMark node={machine.node} />
            {machine.machine}
          </SelectItem>
        ))}
        {!listed && <SelectItem value={node}>{UNLISTED_MACHINE}</SelectItem>}
      </SelectContent>
    </Select>
  )
}

/** When the page last heard from the hub, and a way to read it again now. */
function Freshness({ updated, error, refresh }: { updated: number; error: string | null; refresh: () => void }) {
  const now = useNow()
  return (
    <div className="ml-auto flex items-center gap-1 text-xs text-muted-foreground">
      <span title={updated === 0 ? undefined : new Date(updated).toLocaleString()} data-testid="messaging-freshness">
        {error ? NOT_CURRENT : updated === 0 ? READING : updatedText(updated, now)}
      </span>
      <Button variant="ghost" size="icon-sm" className="pointer-coarse:size-11" aria-label={REFRESH} title={REFRESH} onClick={refresh} data-testid="messaging-refresh">
        <RefreshCwIcon />
      </Button>
    </div>
  )
}

function ViewTabs({ views, current, badges }: { views: readonly MessagingView[]; current: MessagingView; badges: Partial<Record<MessagingView, string>> }) {
  return (
    <nav aria-label={VIEWS} className="-mx-1 flex gap-1 overflow-x-auto border-b px-1">
      {views.map((view) => {
        const Icon = VIEW_ICONS[view]
        return (
          <Link key={view} to="." search={(previous) => nextSearch(previous, { view })} activeOptions={{ exact: true }} aria-current={view === current ? "page" : undefined} className={TAB_LINK} data-testid={`messaging-view-${view}`}>
            <Icon aria-hidden />
            {VIEW_LABELS[view]}
            {badges[view] && <span className={BADGE}>{badges[view]}</span>}
          </Link>
        )
      })}
    </nav>
  )
}

/** Keeps the scroll of the page around `root` for each history entry, and puts it back when Back or Forward returns. */
function useScrollMemory(root: RefObject<HTMLElement | null>) {
  const entry = useRouterState({ select: (state) => state.location.state.__TSR_key ?? String(state.location.state.__TSR_index) })
  useLayoutEffect(() => {
    const scroller = root.current?.closest("[data-testid=space-page-scroller], main")
    if (!scroller) return
    const saved = scrolled.get(entry)
    if (saved !== undefined) scroller.scrollTop = saved
    const remember = () => void scrolled.set(entry, scroller.scrollTop)
    scroller.addEventListener("scroll", remember, { passive: true })
    return () => scroller.removeEventListener("scroll", remember)
  }, [root, entry])
}

/** What the page lists of `data`: all of it, or what the space of the page has and what others share with it. */
function useListed(data: Snapshot | null): Snapshot | null {
  const { view, space, pick } = useHeld()
  if (data === null || view === null || space === null) return data
  const inside = within(view, space.id)
  const agents = pick("agent", data.agents, ({ agent }) => agent.id)
  const isListed = ({ agent, space }: Recipient) => (agent ? agents.includes(agent) : inside.has(space))
  return {
    ...data, agents,
    participants: recipients(data).filter(isListed).flatMap(({ live }) => live ?? []),
    topics: pick("topic", data.topics, ({ name }) => name),
    groups: data.groups.filter(({ name }) => splitName(name).space === space.id),
  }
}

/** Counts the agents and sessions of the other spaces. A session is on the page of its space and of those around it. */
function ParticipantsFoot({ data }: { data: Snapshot }) {
  const { view } = useHeld()
  const people = recipients(data)
  const agents = useSpacesOf("agent", people.flatMap(({ agent }) => (agent ? [agent.agent.id] : [])))
  const sessions = people.flatMap(({ agent, space }) => (agent || view === null ? [] : [[space, ...ancestors(view, space).map(({ id }) => id)]]))
  return <PageFoot rows={[...agents, ...sessions]} view="participants" />
}

function TopicsFoot({ data }: { data: Snapshot }) {
  return <PageFoot rows={useSpacesOf("topic", data.topics.map(({ name }) => name))} view="topics" />
}

const FEET: Partial<Record<MessagingView, ComponentType<{ data: Snapshot }>>> = { participants: ParticipantsFoot, topics: TopicsFoot }

/**
 * The hub's messaging in one place: an overview of what needs the owner, the inbox, who takes part, topics, group work,
 * activity and the routing map, each a view of the same snapshot. The address holds the view, the machine scope and
 * the chosen object, never text, so Back and a shared link find them again.
 */
export function MessagingPage() {
  const router = useRouter()
  const address = useRouterState({ select: (state) => messagingSearch(state.location.search), structuralSharing: true })
  const { data: all, error, refresh, updated, unavailable } = useMessaging(address)
  const data = useListed(all)
  const { space } = useHeld()
  const { openWebhooks } = useShell()
  // No picker shows or clears a machine filter on the page of one space.
  const search = space === null ? resolvedSearch(address, data) : { ...address, node: undefined }
  const views = space === null ? MESSAGING_VIEWS : SPACE_VIEWS
  const view = views.find((known) => known === viewOf(search)) ?? "participants"
  const waiting = tallyText(actionTally(inboxCounts(useApp((state) => state.inboxListing), useApp((state) => state.inboxSummary))))
  const [composing, setComposing] = useState<{ kind: Audience; target: string } | null>(null)
  const [editingTopic, setEditingTopic] = useState(false)
  const root = useRef<HTMLDivElement>(null)
  useFollowedInbox(!unavailable)
  useScrollMemory(root)
  const go = (change: MessagingSearch) => void router.navigate({ to: views.includes(change.view ?? view) ? "." : MESSAGING_PATH, search: (previous) => nextSearch(previous, change) })
  const props: MessagingProps | null = data && {
    data,
    search,
    go,
    refresh,
    compose: (kind = "direct", target = "") => setComposing({ kind, target }),
    newTopic: () => setEditingTopic(true),
  }
  const actions = props && !unavailable && (
    <>
      <Button variant="ghost" size="sm" className="pointer-coarse:min-h-11" onClick={openWebhooks} data-testid="messaging-webhooks">
        <WebhookIcon />
        <span className="max-sm:sr-only">{WEBHOOKS}</span>
      </Button>
      <Button variant="outline" size="sm" className="pointer-coarse:min-h-11" onClick={props.newTopic} data-testid="messaging-new-topic">
        <HashIcon />
        {NEW_TOPIC}
      </Button>
      <Button size="sm" className="pointer-coarse:min-h-11" onClick={() => props.compose()} data-testid="messaging-compose">
        <SquarePenIcon />
        {COMPOSE}
      </Button>
    </>
  )
  const Shown = SHOWN[view]
  const Foot = FEET[view]
  return (
    <div ref={root} className="flex flex-col gap-4" data-testid="messaging" data-view={view}>
      <ScopedPage id="agents">
        <PageHeader title={MESSAGING} topic="messaging" description={space === null ? MESSAGING_DETAIL : SPACE_DETAIL} actions={actions} />
        {unavailable ? (
          <EmptyState icon={MessagesSquareIcon} data-testid="messaging-unavailable">{MESSAGING_UNAVAILABLE}</EmptyState>
        ) : props === null ? (
          error ? (
            <Notice tone="danger" role="alert" action={<Button size="sm" variant="outline" onClick={refresh} data-testid="messaging-retry">{RETRY}</Button>} data-testid="messaging-error">{error}</Notice>
          ) : (
            <p role="status" className="text-sm text-muted-foreground" data-testid="messaging-loading">{READING}</p>
          )
        ) : (
          <>
            {space === null && (
              <div className="flex flex-wrap items-center gap-2">
                <ScopePicker data={props.data} node={search.node} go={go} />
                <Freshness updated={updated} error={error} refresh={refresh} />
              </div>
            )}
            <ViewTabs views={views} current={view} badges={{ inbox: waiting ?? undefined }} />
            {error && <Notice tone="warning" role="alert" data-testid="messaging-stale">{`${STALE} ${error}`}</Notice>}
            {search.node !== undefined && !props.data.machines.some((machine) => machine.node === search.node) && (
              <Notice tone="warning" action={<Button size="sm" variant="outline" onClick={() => go({ node: undefined })} data-testid="messaging-all-machines">{ALL_MACHINES}</Button>} data-testid="messaging-unlisted">
                {UNLISTED_DETAIL}
              </Notice>
            )}
            <Suspense fallback={<p role="status" className="text-sm text-muted-foreground">{LOADING_VIEW}</p>}>
              <Shown key={view} {...props} />
            </Suspense>
            {all && Foot && <Foot data={all} />}
            {composing && <Compose {...props} kind={composing.kind} target={composing.target} close={() => setComposing(null)} />}
            {editingTopic && <TopicEditor {...props} close={() => setEditingTopic(false)} />}
          </>
        )}
      </ScopedPage>
    </div>
  )
}
