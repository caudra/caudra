import { ChevronDownIcon, FilePlusIcon, GitBranchIcon, GitGraphIcon, KanbanIcon, MessageSquarePlusIcon, SearchIcon, SquareTerminalIcon } from "lucide-react"
import { cn } from "cn"
import { useContext, useEffect, useMemo, useRef, type ReactNode } from "react"
import { useNavigate } from "@tanstack/react-router"
import { useShallow } from "zustand/react/shallow"

import { useAttention, visitGroup } from "#web/attention/context"
import { needsAttention } from "@/apps/attention"
import { groupOf, type CenterTab, type TabId, type WorktreeRef } from "@/center/model"
import { NEW_FILE, useCreateCommands, useMachineNotes, type NewTabItem } from "#web/center/new-tab-items"
import { FileTypeIcon } from "#web/components/file-icon"
import { NEW_SESSION, SEARCH_EVERYTHING, ShellContext } from "#web/components/shell"
import { RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import type { OverviewCard } from "@/home/api"
import { AppAttentionItem, AppsSection, useHomeApps } from "#web/home/apps"
import { useInPicked } from "#web/spaces/page-scope"
import { GraphPreview, useGraphPreview } from "#web/home/graph-preview"
import { homeFiles, homePlaces, homeSessionRows, homeSessions, projectName, scopeName, soleCheckout, type HomeFile, type HomePlace, type HomeState } from "#web/home/model"
import { useOverview } from "#web/home/use-overview"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { useNow } from "#web/hooks/use-now"
import { Disclosure, MachineBadge, Panel, Row, Rows, Section, useSectionOpen } from "#web/home/section"
import { MachineMark } from "#web/nodes/machine-mark"
import { nodeOf, type NodeId } from "@/lib/node"
import { baseName } from "@/lib/paths"
import { randomId } from "@/lib/random-id"
import { NO_PROJECTS, PLACE_SEPARATOR } from "@/projects/api"
import { MADE_BY, makerOf } from "@/projects/forest"
import { ALL_PROJECTS, usePick } from "#web/projects/project-tree"
import { usePlaceActivity } from "#web/projects/use-place-activity"
import { ActivityMark } from "#web/sessions/activity-mark"
import { OriginChip } from "#web/sessions/origin-chip"
import type { ListedSession } from "@/sessions/api"
import { activity, age } from "@/sessions/organization"
import { useSessionLabel } from "#web/sessions/session-row"
import SessionStarter from "#web/sessions/session-starter"
import { SetupChecklist } from "#web/home/setup-checklist"
import { pickedHome, sessionPlace } from "@/spaces/place"
import { machineReachable, remoteMachines, useApp } from "@/store"
import { useWorkbenchClient } from "#web/workbench/use-worktree"

const OVERVIEW_LIMIT = 20
const ACTIVE_ROWS = 3
const LIST_ROWS = 5
const GRAPH_COMMITS = 10
const START = "Start"
const OPEN_GRAPH = "Open graph"
const NEEDS_YOU = "Needs you"
const WORKING = "Working"
const RESUME = "Resume"
const RECENT_FILES = "Recent files"
const PLACES = "Projects & worktrees"
const BOARD_CARDS = "Board cards"
const COMMIT_GRAPH = "Commit graph"
export const MACHINES = "Machines"
const CREATE = "Create"
const OPEN_BOARD = "Open board"
const OPEN_TERMINAL = "Open terminal"
/** A place's indent by how many linked worktrees it sits under, the deepest lining up with the last. */
const INDENTS = ["", "pl-4", "pl-8", "pl-12"]
const CREATE_BUTTON = "min-h-9 pointer-coarse:min-h-11"

const count = (total: number, noun: string) => `${total} ${total === 1 ? noun : `${noun}s`}`

function SessionItem({ session }: { session: ListedSession }) {
  const now = useNow()
  const open = useApp((state) => state.open)
  const title = useSessionLabel(session)
  const mark = useApp(useShallow((state) => activity(state, [session.id])))
  const { space, place } = useApp(useShallow((state) => sessionPlace(state, session, pickedHome(state))))
  return (
    <Row
      testId="home-session"
      data-session-id={session.id}
      title={title}
      space={space}
      details={[place, mark.pill === null && session.updatedAt ? age(session.updatedAt, now) : null]}
      badge={<MachineBadge node={nodeOf(session)} />}
      mark={<ActivityMark activity={mark} />}
      onOpen={() => open(session, "tab")}
    />
  )
}

/** What opens the board and the graph of checkout `ref`, when given, and a terminal. */
function placeActions(prefix: string, ref: WorktreeRef | null, reachable: boolean, opens: (tab: CenterTab) => void, openTerminal: () => void): RowAction[] {
  const actions: RowAction[] = ref === null ? [] : [
    { label: OPEN_BOARD, icon: KanbanIcon, testId: `${prefix}-board`, disabled: !reachable, movesFocus: true, onSelect: () => opens({ kind: "board", ...ref }) },
    { label: OPEN_GRAPH, icon: GitGraphIcon, testId: `${prefix}-graph`, disabled: !reachable, movesFocus: true, onSelect: () => opens({ kind: "graph", ...ref }) },
  ]
  actions.push({ label: OPEN_TERMINAL, icon: SquareTerminalIcon, testId: `${prefix}-terminal`, disabled: !reachable, movesFocus: true, onSelect: openTerminal })
  return actions
}

function PlaceItem({ place, group }: { place: HomePlace; group: string | undefined }) {
  const pick = usePick()
  const node = nodeOf(place.group)
  const { root } = place.group
  const reachable = useApp((state) => machineReachable(state, node))
  const openCenterTab = useApp((state) => state.openCenterTab)
  const openTerminal = useApp((state) => state.openTerminal)
  const mark = usePlaceActivity({ root, node })
  const opens = (tab: CenterTab) => openCenterTab(tab, { group, focus: true })
  const ref = place.worktree === null ? null : refOf({ node, worktree: place.worktree.id })
  const actions = placeActions("home-place", ref, reachable, opens, () => void openTerminal(root, undefined, node, group))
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
          <Button type="button" variant="ghost" size="icon-sm" className="shrink-0 pointer-coarse:size-11" title={newSession} aria-label={newSession} data-testid="home-place-new-session" disabled={!reachable} onClick={() => opens({ kind: "chat-new", nonce: randomId(), node, cwd: root })}>
            <MessageSquarePlusIcon />
          </Button>
          <RowMenu label={`Actions for ${place.label}`} actions={actions} testId="home-place-menu" />
        </>
      }
    />
  )
}

function refOf(item: { node: NodeId; instance?: string | undefined; worktree: string }): WorktreeRef {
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
      details={[project, card.lane_name, linked === 0 ? null : count(linked, "session")]}
      badge={<MachineBadge node={card.node} />}
      onOpen={() => openBoardCard(refOf(card), card.card)}
    />
  )
}

function FileItem({ file: { file, place }, group }: { file: HomeFile; group: string | undefined }) {
  const openCenterTab = useApp((state) => state.openCenterTab)
  const folder = file.path.includes("/") ? file.path.slice(0, file.path.lastIndexOf("/")) : null
  return (
    <Row
      testId="home-file"
      data-path={file.path}
      title={baseName(file.path)}
      details={[folder, place]}
      icon={<FileTypeIcon path={file.path} className="size-4 shrink-0" />}
      badge={<MachineBadge node={file.node} />}
      onOpen={() => openCenterTab({ kind: "file", ...refOf(file), path: file.path }, { group, focus: true })}
    />
  )
}

function MachineItem({ machine }: { machine: { id: NodeId; label: string; sessions: { total: number } } }) {
  const navigate = useNavigate()
  const reachable = useApp((state) => machineReachable(state, machine.id))
  return (
    <Row
      testId="home-machine"
      data-node={machine.id}
      title={machine.label}
      icon={<MachineMark node={machine.id} />}
      details={[reachable ? "Online" : "Offline", count(machine.sessions.total, "session")]}
      onOpen={() => void navigate({ to: "/nodes/$node/overview", params: { node: machine.id } })}
    />
  )
}

/** A create command as a button, or, when it asks where first, as a menu of the places. */
function CreateButton({ item }: { item: NewTabItem }) {
  const places = item.places
  const { names, refusals } = useMachineNotes([...new Set((places ?? []).map((place) => place.node))])
  const face = <>{item.icon}{item.short}</>
  if (places === undefined) {
    return <Button type="button" variant="ghost" size="sm" className={CREATE_BUTTON} disabled={item.disabled} title={item.note ?? item.label} data-testid={`home-${item.id}`} onClick={item.run}>{face}</Button>
  }
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button type="button" variant="ghost" size="sm" className={CREATE_BUTTON} disabled={item.disabled} title={item.label} data-testid={`home-${item.id}`}>{face}<ChevronDownIcon /></Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="start" className="max-h-(--radix-dropdown-menu-content-available-height) max-w-80 overflow-y-auto">
        {places.length === 0 ? <DropdownMenuItem disabled>{NO_PROJECTS}</DropdownMenuItem> : places.map((place) => {
          const refusal = item.refuses ? refusals[place.node] : null
          const note = refusal ?? names[place.node]
          return (
            <DropdownMenuItem key={place.key} disabled={refusal != null} onSelect={place.open} data-testid="open-in">
              <span className="min-w-0 flex-1 truncate">{place.label}</span>
              {names[place.node] && <MachineMark node={place.node} />}
              {note && <span className="max-w-1/2 truncate text-xs text-muted-foreground">{note}</span>}
            </DropdownMenuItem>
          )
        })}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/** What Home makes: terminals, browser tabs and files. A phone folds the kinds of file into one menu. */
function CreateStrip({ group, worktree, phone }: { group: string; worktree: WorktreeRef | undefined; phone: boolean }) {
  const { open, files } = useCreateCommands(group, undefined, worktree)
  return (
    <section className="flex flex-wrap gap-1" aria-label={CREATE} data-testid="home-create">
      {open.map((item) => <CreateButton key={item.id} item={item} />)}
      {phone ? (
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <Button type="button" variant="ghost" size="sm" className={CREATE_BUTTON} data-testid="home-new-file-menu"><FilePlusIcon />{`${NEW_FILE}…`}<ChevronDownIcon /></Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="start">
            {files.map((item) => <DropdownMenuItem key={item.id} onSelect={item.run} data-testid={`home-${item.id}`}>{item.icon}{item.short}</DropdownMenuItem>)}
          </DropdownMenuContent>
        </DropdownMenu>
      ) : files.map((item) => <CreateButton key={item.id} item={item} />)}
    </section>
  )
}

/** Where Home stands, with what opens there and the palette. */
function Header({ heading, node, branch, actions }: { heading: string; node: NodeId | null; branch: string | null; actions: RowAction[] }) {
  const shell = useContext(ShellContext)
  const online = useApp((state) => state.connection === "online")
  return (
    <header className="flex min-w-0 flex-wrap items-center gap-2">
      <h1 className="min-w-0 truncate text-lg font-semibold" data-testid="home-heading">{heading}</h1>
      {branch !== null && <span className="flex min-w-0 items-center gap-1 rounded-full border px-2 py-0.5 text-xs text-muted-foreground" data-testid="home-branch"><GitBranchIcon className="size-3 shrink-0" /><span className="truncate">{branch}</span></span>}
      {node !== null && <MachineBadge node={node} />}
      <span className="ml-auto flex items-center gap-1">
        {actions.map(({ label, icon: Icon, testId, disabled, onSelect }) => (
          <Button key={label} type="button" variant="ghost" size="icon-sm" className="pointer-coarse:size-11" title={label} aria-label={label} data-testid={testId} disabled={disabled} onClick={onSelect}>
            {Icon && <Icon />}
          </Button>
        ))}
        <Button type="button" variant="outline" size="sm" className={CREATE_BUTTON} disabled={!online || shell === null} title={SEARCH_EVERYTHING} data-testid="home-search" onClick={() => shell?.openPalette()}>
          <SearchIcon />
          Search
        </Button>
      </span>
    </header>
  )
}

function GraphSection({ checkout, group, shown }: { checkout: NonNullable<ReturnType<typeof soleCheckout>>; group: string | undefined; shown: boolean }) {
  const openCenterTab = useApp((state) => state.openCenterTab)
  const openGraph = (
    <Button type="button" variant="link" size="sm" className="ml-auto h-auto shrink-0 px-0 pointer-coarse:min-h-11" data-testid="home-open-graph" onClick={() => openCenterTab({ kind: "graph", ...checkout.ref }, { group, focus: true })}>
      {OPEN_GRAPH}
    </Button>
  )
  return (
    <Panel title={COMMIT_GRAPH} testId="home-commits" aside={openGraph}>
      {shown && <GraphRows worktree={checkout.ref} group={group} />}
    </Panel>
  )
}

function GraphRows({ worktree, group }: { worktree: WorktreeRef; group: string | undefined }) {
  const client = useWorkbenchClient(worktree.worktree, worktree.node)
  const preview = useGraphPreview(client, GRAPH_COMMITS)
  return <GraphPreview preview={preview} worktree={worktree} group={group} />
}

/** A section folded to `title` and `summary`, its rows shown once opened. */
function Folded({ id, title, summary, testId, rows }: { id: string; title: string; summary: string | null; testId: string; rows: ReactNode[] | null }) {
  const [open, setOpen] = useSectionOpen(id)
  return (
    <Disclosure title={title} summary={summary} testId={testId} open={open} setOpen={setOpen}>
      <Rows rows={rows} limit={LIST_ROWS} />
    </Disclosure>
  )
}

export default function Home({ id, shown }: { id: TabId; shown: boolean }) {
  const starter = useRef<HTMLTextAreaElement>(null)
  const phone = usePhoneLayout()
  const now = useNow()
  const group = useApp((state) => groupOf(state.center, id))
  const rowsOf = useMemo(homeSessionRows, [])
  const inputs: HomeState = useApp(
    useShallow((state) => ({
      statuses: state.statuses,
      sessions: rowsOf(state.sessions),
      unseenSessions: state.unseenSessions,
      known: state.known,
      listed: state.listed,
      projectTree: state.projectTree,
      nodeProjects: state.nodeProjects,
      group: state.group,
      space: state.space,
      spaces: state.spaces,
      nodeListing: state.nodeListing,
      workingOrder: state.workingOrder,
    }))
  )
  const recentFiles = useApp((state) => state.recentFiles)
  const sessions = useMemo(() => homeSessions(inputs), [inputs])
  const places = useMemo(() => homePlaces(inputs), [inputs])
  const files = useMemo(() => homeFiles(inputs, recentFiles, LIST_ROWS), [inputs, recentFiles])
  const machines = useMemo(() => remoteMachines(inputs), [inputs])
  const online = useApp((state) => machines.filter((machine) => machineReachable(state, machine.id)).length)
  const checkout = soleCheckout(places)
  const scopeNode = inputs.group !== null ? nodeOf(inputs.group) : checkout === null ? null : nodeOf(checkout.place.group)
  const reachable = useApp((state) => scopeNode === null || machineReachable(state, scopeNode))
  const openCenterTab = useApp((state) => state.openCenterTab)
  const openTerminal = useApp((state) => state.openTerminal)
  const learnSessions = useApp((state) => state.learnSessions)
  const unknown = sessions.unknown.join("\n")
  useEffect(() => {
    if (shown && unknown !== "") void learnSessions(unknown.split("\n"))
  }, [shown, unknown, learnSessions])
  const { overview, error } = useOverview(shown, OVERVIEW_LIMIT)
  const apps = useHomeApps(shown)
  const inPicked = useInPicked("app")
  const pickedApps = apps.filter(({ name }) => inPicked(name))
  const terminalRoot = inputs.group?.root ?? checkout?.place.group.root ?? null
  const actions = scopeNode === null || terminalRoot === null ? [] : placeActions("home-scope", checkout?.ref ?? null, reachable, (tab) => openCenterTab(tab, { group, focus: true }), () => void openTerminal(terminalRoot, undefined, scopeNode, group))
  const sessionRows = (rows: ListedSession[]) => rows.map((session) => <SessionItem key={session.id} session={session} />)
  const cards = overview?.cards ?? null
  const attention = useAttention()
  const hubIssues = attention.groups.filter(({ items: [first] }) => first?.kind === "review" || first?.kind === "quota" || first?.kind === "login")
  const needs = [
    ...(attention.total ? [<Row key="global" title={`See all (${attention.total})`} details={["Across all projects"]} onOpen={() => attention.overview()} testId="home-all-issues" />] : []),
    ...sessionRows(sessions.needs),
    ...hubIssues.map(group => <Row key={group.id} title={group.label} details={["Hub"]} onOpen={() => visitGroup(attention, group)} testId="home-hub-issue" />),
    ...apps.filter(needsAttention).map((app) => <AppAttentionItem key={app.name} app={app} />),
  ]
  const active = needs.length > 0 || sessions.working.length > 0 || sessions.recent.length > 0
  const context = checkout !== null
    ? <GraphSection checkout={checkout} group={group} shown={shown} />
    : places.length > 1 && <Section title={PLACES} testId="home-places" rows={places.map((place) => <PlaceItem key={place.key} place={place} group={group} />)} limit={LIST_ROWS} />
  return (
    <div className="@container min-h-0 flex-1 overflow-auto" data-testid="home-page">
      <div className="mx-auto grid w-full max-w-6xl gap-6 p-4 md:p-6">
        <Header heading={scopeName(inputs) ?? ALL_PROJECTS} node={scopeNode} branch={checkout?.worktree.branch ?? null} actions={actions} />
        <SetupChecklist focusStarter={() => starter.current?.focus()} />
        <section aria-label={START} className="grid min-w-0 gap-3">
          <SessionStarter placement="tab" promptRef={starter} offersIncognito />
          {group !== undefined && <CreateStrip group={group} worktree={checkout?.ref} phone={phone} />}
        </section>
        {error !== null && <Notice tone="danger" role="alert">{error}</Notice>}
        <div className={cn("grid min-w-0 items-start gap-6 empty:hidden", active && context && "@4xl:grid-cols-2")}>
          {active && (
            <div className="grid min-w-0 gap-6">
              <Section title={NEEDS_YOU} testId="home-needs" rows={needs} limit={ACTIVE_ROWS} />
              <Section title={`${WORKING}${PLACE_SEPARATOR}${sessions.working.length}`} testId="home-working" rows={sessionRows(sessions.working)} limit={ACTIVE_ROWS} />
              <Section title={RESUME} testId="home-resume" rows={sessionRows(sessions.recent)} limit={ACTIVE_ROWS} />
            </div>
          )}
          {context}
        </div>
        <div className="grid min-w-0 gap-3 border-t pt-4 empty:hidden" data-testid="home-more">
          {files.length > 0 && <Folded id="files" title={RECENT_FILES} summary={count(files.length, "file")} testId="home-files" rows={files.map((file) => <FileItem key={`${file.file.node}/${file.file.worktree}/${file.file.path}`} file={file} group={group} />)} />}
          {cards !== null && cards.length > 0 && <Folded id="cards" title={BOARD_CARDS} summary={count(cards.length, "card")} testId="home-cards" rows={cards.map((card) => <CardItem key={`${card.node}/${card.repository}/${card.card}`} card={card} />)} />}
          {pickedApps.length > 0 && <AppsSection apps={pickedApps} summary={count(pickedApps.length, "app")} limit={LIST_ROWS} group={group} now={now} />}
          {machines.length > 0 && <Folded id="machines" title={MACHINES} summary={`${online} online`} testId="home-machines" rows={machines.map((machine) => <MachineItem key={machine.id} machine={machine} />)} />}
        </div>
      </div>
    </div>
  )
}
