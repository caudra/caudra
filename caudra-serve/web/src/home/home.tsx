import { GitGraphIcon, KanbanIcon, MessageSquarePlusIcon, SquareTerminalIcon } from "lucide-react"
import { cn } from "cn"
import { useContext, useEffect, useMemo } from "react"
import { useShallow } from "zustand/react/shallow"

import { groupOf, type CenterTab, type TabId, type WorktreeRef } from "@/center/model"
import { HOME_LABEL } from "#web/center/tab-menu"
import { NEW_SESSION, ShellContext } from "#web/components/shell"
import { RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import type { OverviewCard, OverviewCommit } from "@/home/api"
import { homePlaces, homeSessions, projectName, scopeName, type HomePlace, type HomeState } from "#web/home/model"
import { useOverview } from "#web/home/use-overview"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { useNow } from "#web/hooks/use-now"
import { MachineBadge, Row, Section } from "#web/home/section"
import { nodeOf, type NodeId } from "@/lib/node"
import { randomId } from "@/lib/random-id"
import { placeLabel } from "@/projects/api"
import { MADE_BY, makerOf } from "@/projects/forest"
import { usePick } from "#web/projects/project-tree"
import { usePlaceActivity } from "#web/projects/use-place-activity"
import { ActivityMark } from "#web/sessions/activity-mark"
import { OriginChip } from "#web/sessions/origin-chip"
import type { ListedSession } from "@/sessions/api"
import { activity, age } from "@/sessions/organization"
import { useSessionLabel } from "#web/sessions/session-row"
import SessionStarter from "#web/sessions/session-starter"
import { machineReachable, projectsOf, remoteMachines, useApp } from "@/store"
import { relativeTime } from "#web/workbench/source-control/graph/format"

const OVERVIEW_LIMIT = 20
const DESKTOP_ROWS = 6
const PHONE_ROWS = 4
export const OPEN_GRAPH = "Open graph"
export const NEEDS_YOU = "Needs you"
export const WORKING_NOW = "Working now"
export const RECENT_SESSIONS_LABEL = "Recent sessions"
export const PLACES = "Projects & worktrees"
export const BOARD_CARDS = "Board cards"
export const RECENT_COMMITS = "Recent commits"
export const MACHINES = "Machines"
const OPEN_BOARD = "Open board"
const OPEN_TERMINAL = "Open terminal"
/** A place's indent by how many linked worktrees it sits under, the deepest lining up with the last. */
const INDENTS = ["", "pl-4", "pl-8", "pl-12"]

function SessionItem({ session }: { session: ListedSession }) {
  const now = useNow()
  const open = useApp((state) => state.open)
  const title = useSessionLabel(session)
  const mark = useApp(useShallow((state) => activity(state, [session.id])))
  const place = useApp((state) => placeLabel(session.cwd, projectsOf(state, nodeOf(session)) ?? []))
  return (
    <Row
      testId="home-session"
      data-session-id={session.id}
      title={title}
      details={[place, mark.pill === null && session.updatedAt ? age(session.updatedAt, now) : null]}
      badge={<MachineBadge node={nodeOf(session)} />}
      mark={<ActivityMark activity={mark} />}
      onOpen={() => open(session, "tab")}
    />
  )
}

function PlaceItem({ place, group }: { place: HomePlace; group: string | undefined }) {
  const pick = usePick()
  const node = nodeOf(place.group)
  const { instance, root } = place.group
  const reachable = useApp((state) => machineReachable(state, node))
  const openCenterTab = useApp((state) => state.openCenterTab)
  const openTerminal = useApp((state) => state.openTerminal)
  const mark = usePlaceActivity({ root, node })
  const opens = (tab: CenterTab) => openCenterTab(tab, { group, focus: true })
  const ref = place.worktree === null ? null : refOf({ node, instance, worktree: place.worktree.id })
  const actions: RowAction[] = ref === null ? [] : [
    { label: OPEN_BOARD, icon: KanbanIcon, testId: "home-place-board", disabled: !reachable, movesFocus: true, onSelect: () => opens({ kind: "board", ...ref }) },
    { label: OPEN_GRAPH, icon: GitGraphIcon, testId: "home-place-graph", disabled: !reachable, movesFocus: true, onSelect: () => opens({ kind: "graph", ...ref }) },
  ]
  actions.push({ label: OPEN_TERMINAL, icon: SquareTerminalIcon, testId: "home-place-terminal", disabled: !reachable, movesFocus: true, onSelect: () => void openTerminal(root, undefined, node, group) })
  const newSession = `${NEW_SESSION} in ${place.label}`
  return (
    <Row
      testId="home-place"
      data-root={root}
      data-depth={String(place.depth)}
      indent={INDENTS[Math.min(place.depth, INDENTS.length - 1)]}
      title={place.label}
      details={[root]}
      badge={<MachineBadge node={node} />}
      mark={<ActivityMark activity={mark} />}
      onOpen={() => pick(place.group)}
      actions={
        <>
          {place.worktree !== null && <OriginChip origin={makerOf(place.worktree)} made={MADE_BY} live testId="home-place-origin" className="mx-1" />}
          <Button type="button" variant="ghost" size="icon-sm" className="shrink-0 pointer-coarse:size-11" title={newSession} aria-label={newSession} data-testid="home-place-new-session" disabled={!reachable} onClick={() => opens({ kind: "chat-new", nonce: randomId(), node, ...(instance === undefined ? {} : { instance }), cwd: root })}>
            <MessageSquarePlusIcon />
          </Button>
          <RowMenu label={`Actions for ${place.label}`} actions={actions} testId="home-place-menu" />
        </>
      }
    />
  )
}

function refOf(item: { node: NodeId; instance?: string; worktree: string }): WorktreeRef {
  return { node: item.node, ...(item.instance === undefined ? {} : { instance: item.instance }), worktree: item.worktree }
}

function CardItem({ card }: { card: OverviewCard }) {
  const openBoardCard = useApp((state) => state.openBoardCard)
  const project = useApp((state) => projectName(state, card.node, card.project))
  const linked = card.sessions.length
  return (
    <Row
      testId="home-card"
      data-card={card.card}
      title={card.title}
      details={[project, card.lane_name, linked === 0 ? null : `${linked} ${linked === 1 ? "session" : "sessions"}`]}
      badge={<MachineBadge node={card.node} />}
      onOpen={() => openBoardCard(refOf(card), card.card)}
    />
  )
}

function CommitItem({ commit, group }: { commit: OverviewCommit; group: string | undefined }) {
  const now = useNow()
  const openCenterTab = useApp((state) => state.openCenterTab)
  const open = useApp((state) => state.open)
  const project = useApp((state) => projectName(state, commit.node, commit.project))
  const { origin } = commit
  return (
    <Row
      testId="home-commit"
      data-commit={commit.id}
      title={commit.summary}
      details={[project, commit.branch, commit.author, relativeTime(commit.time, now)]}
      badge={<MachineBadge node={commit.node} />}
      onOpen={() => openCenterTab({ kind: "commit", id: commit.id, ...refOf(commit) }, { group, focus: true })}
      actions={
        origin !== null && (
          <Button
            type="button"
            variant="ghost"
            size="sm"
            className="max-w-40 shrink-0 text-xs text-muted-foreground"
            title={`From ${origin.title}`}
            data-testid="home-commit-origin"
            onClick={() => open({ id: origin.session, title: origin.title, cwd: origin.cwd, node: commit.node, ...(commit.instance === undefined ? {} : { instance: commit.instance }) }, "tab")}
          >
            <span className="truncate">{origin.title}</span>
          </Button>
        )
      }
    />
  )
}

function MachineItem({ machine }: { machine: { id: NodeId; label: string; sessions: { total: number } } }) {
  const shell = useContext(ShellContext)
  const reachable = useApp((state) => machineReachable(state, machine.id))
  return (
    <Row
      testId="home-machine"
      data-node={machine.id}
      title={machine.label}
      details={[reachable ? "Online" : "Offline", `${machine.sessions.total} ${machine.sessions.total === 1 ? "session" : "sessions"}`]}
      onOpen={() => shell?.openNodes()}
    />
  )
}

/** The commits' one checkout, when they all come from one. */
function soleCheckout(commits: OverviewCommit[]): WorktreeRef | null {
  const [first] = commits
  if (first === undefined) return null
  const ref = refOf(first)
  return commits.every((commit) => commit.node === ref.node && commit.instance === ref.instance && commit.worktree === ref.worktree) ? ref : null
}

/** The overview of what goes on in the picked row's scope, and where new sessions start. */
export default function Home({ id, shown }: { id: TabId; shown: boolean }) {
  const phone = usePhoneLayout()
  const limit = phone ? PHONE_ROWS : DESKTOP_ROWS
  const group = useApp((state) => groupOf(state.center, id))
  const inputs: HomeState = useApp(
    useShallow((state) => ({
      statuses: state.statuses,
      sessions: state.sessions,
      unseenSessions: state.unseenSessions,
      known: state.known,
      listed: state.listed,
      projectTree: state.projectTree,
      nodeProjects: state.nodeProjects,
      group: state.group,
      nodeListing: state.nodeListing,
      workingOrder: state.workingOrder,
    }))
  )
  const sessions = useMemo(() => homeSessions(inputs), [inputs])
  const places = useMemo(() => homePlaces(inputs), [inputs])
  const machines = useMemo(() => remoteMachines(inputs), [inputs])
  const heading = scopeName(inputs) ?? HOME_LABEL
  const learnSessions = useApp((state) => state.learnSessions)
  const unknown = sessions.unknown.join("\n")
  useEffect(() => {
    if (shown && unknown !== "") void learnSessions(unknown.split("\n"))
  }, [shown, unknown, learnSessions])
  const { overview, error } = useOverview(shown, OVERVIEW_LIMIT)
  const openCenterTab = useApp((state) => state.openCenterTab)
  const graph = overview === null ? null : soleCheckout(overview.commits)
  const sessionRows = (rows: ListedSession[]) => rows.map((session) => <SessionItem key={session.id} session={session} />)
  return (
    <div className="min-h-0 flex-1 overflow-auto" data-testid="home-page">
      <div className="mx-auto grid w-full max-w-6xl gap-6 p-4 md:p-6">
        <h1 className="truncate text-lg font-semibold">{heading}</h1>
        <SessionStarter placement="tab" />
        {error !== null && <Notice tone="danger" role="alert">{error}</Notice>}
        <div className={cn("grid min-w-0 gap-6", !phone && "grid-cols-2 items-start")}>
          <div className="grid min-w-0 gap-6">
            <Section title={NEEDS_YOU} testId="home-needs" rows={sessionRows(sessions.needs)} limit={limit} empty="Nothing waits on you." />
            <Section title={WORKING_NOW} testId="home-working" rows={sessionRows(sessions.working)} limit={limit} />
            <Section title={RECENT_SESSIONS_LABEL} testId="home-recent" rows={sessionRows(sessions.recent)} limit={phone ? PHONE_ROWS : sessions.recent.length} empty="No sessions yet." />
          </div>
          <div className="grid min-w-0 gap-6">
            <Section title={PLACES} testId="home-places" rows={places.map((place) => <PlaceItem key={place.key} place={place} group={group} />)} limit={limit} />
            <Section title={BOARD_CARDS} testId="home-cards" rows={overview?.cards.map((card) => <CardItem key={`${card.node}/${card.instance ?? ""}/${card.repository}/${card.card}`} card={card} />) ?? null} limit={limit} />
            <Section
              title={RECENT_COMMITS}
              testId="home-commits"
              rows={overview?.commits.map((commit) => <CommitItem key={`${commit.node}/${commit.instance ?? ""}/${commit.worktree}/${commit.id}`} commit={commit} group={group} />) ?? null}
              limit={limit}
              more={graph === null ? undefined : { label: OPEN_GRAPH, run: () => openCenterTab({ kind: "graph", ...graph }, { group, focus: true }) }}
            />
            <Section title={MACHINES} testId="home-machines" rows={machines.map((machine) => <MachineItem key={machine.id} machine={machine} />)} limit={limit} />
          </div>
        </div>
      </div>
    </div>
  )
}
