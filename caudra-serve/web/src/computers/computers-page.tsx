import { useState, type DragEvent } from "react"
import { useRouter, useRouterState } from "@tanstack/react-router"
import { MonitorIcon, PlusIcon, TimerIcon } from "lucide-react"
import { useShallow } from "zustand/react/shallow"

import { UNAVAILABLE, type Computer, type ComputerImage, type FailedCreate } from "@/computers/api"
import { selectAllComputers } from "@/computers/bulk"
import { FIREWALLS } from "@/computers/firewall"
import { START_DISPOSABLE, type LaunchedTask } from "@/computers/launches"
import { chosenKey, chosenOf } from "@/computers/selection"
import { COMPUTERS_TAB, kindOf, NEW_TEMPLATE, TEMPLATES } from "@/computers/templates"
import { COMPUTERS_TITLE } from "@/computers/text"
import { fenced } from "@/computers/transfers"
import type { FleetPick } from "@/computers/updates"
import { docsAddress } from "@/docs/address"
import { useNodeComputers, useWatchedComputers, useWatchTemplates } from "@/headless/use-computers"
import { useComputerTransfers } from "@/headless/use-computer-transfers"
import { useComputerUpdate } from "@/headless/use-computer-updates"
import { useNodeFirewalls } from "@/headless/use-firewalls"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { GENERAL, type SpaceId } from "@/spaces/api"
import { COMPUTERS_AWAY } from "@/spaces/text"
import { everyMachine, followsSpaces, machineLabel, nodeComputers, nodeOffline, useApp } from "@/store"
import { ActionCard } from "#web/components/surfaces/action-card"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { StickyStack } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Tabs, TabsList, TabsTrigger } from "#web/components/ui/tabs"
import { useDocsNavigation } from "#web/docs/navigation"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import topics from "#web/docs/topics.json"
import { PageHeader } from "#web/fleet/layout"
import { MachineMark } from "#web/nodes/machine-mark"
import { PageFoot, ScopedPage, useHeld, useItemMenu, useSpacesOf, type ItemMenu } from "#web/spaces/page-scope"
import { computersSearch, FIREWALLS_TAB, TEMPLATES_TAB, useNewComputer, useOpenTemplate, type ComputersSearch } from "./address"
import { ComputerCard, OFFLINE, OFFLINE_LISTED, OFFLINE_UNLISTED, type RowDrag, type RowSelection } from "./computer-card"
import { ComputersBulkBar, MachineBar, selectionKeys, useMachineSelection, type ChosenComputer } from "./computer-selection"
import { creatable, templatable } from "./creatable"
import { NEW_COMPUTER } from "./create-dialog"
import { FirewallsTab } from "./firewalls-tab"
import { FleetUpdateDialog } from "./fleet-update-dialog"
import { CreateComputerDialog } from "./new-computer-dialog"
import { FailedCreateCard, FailedRead, RuntimeCard } from "./parts"
import { NewTemplateDialog } from "./template-dialogs"
import { StartDisposableSheet } from "./start-disposable"
import { TaskCard } from "./task-card"
import { TemplatesTab } from "./templates-tab"
import { TransferSheet, type TransferRequest } from "./transfer-dialog"
import { TransferDialog, TransferPill } from "./transfer-status"
import { UpdateBanner, UpdateDialog, type UpdateRequest } from "./update-dialog"

export { DESKTOP, OFFLINE, OFFLINE_LISTED, OFFLINE_UNLISTED } from "./computer-card"

export const COMPUTERS_DETAIL = "Virtual machines on this server and the machines linked to it. Each has its own disk and terminals, and you and your agents share them."
export const NO_COMPUTERS = "No computers here yet. Each one is a Linux machine separate from its host."
const HOST_REQUIREMENTS = "To host computers, use Linux with KVM or the ARM64 build of Caudra on an Apple Silicon Mac with macOS 14 or later."
export const NO_SERVICE = `This server does not run computers. ${HOST_REQUIREMENTS}`
export const NO_MACHINE_SERVICE = `This machine does not run computers. ${HOST_REQUIREMENTS}`
export const LOADING_COMPUTERS = "Loading computers…"
export const HOW_COMPUTERS_WORK = "How computers work"

function HowComputersWork() {
  const { open } = useDocsNavigation()
  return (
    <Button variant="link" size="sm" className="pointer-coarse:min-h-11" onClick={() => open(docsAddress(topics.computers) ?? undefined)}>
      {HOW_COMPUTERS_WORK}
    </Button>
  )
}

const NO_TASKS: LaunchedTask[] = []
export const DROP_TO_MOVE = "Drop to move here"

/** The spaces whose pages have what a machine was asked for in `space`. There is none when it does not follow these spaces. */
const askedIn = ({ space = GENERAL }: { space?: SpaceId }, follows: boolean) => (follows ? [space] : [])

/** Tells the spaces whose pages have a task that this page started: those of its computer, or the one it was started in
 * while the hub names no such computer, as at first and once it is gone. */
function useSpacesOfTask(): (task: LaunchedTask, follows: boolean) => SpaceId[] {
  const { spacesOf } = useHeld()
  const items = useApp((state) => state.spaceItems?.items) ?? []
  return (task, follows) => (items.some(({ kind, item }) => kind === "computer" && item === task.id) ? spacesOf("computer", task.id) : askedIn(task, follows))
}

/** The tasks this page started on `node`, on the page of a space only those it has. */
function useStartedTasks(node: NodeId): LaunchedTask[] {
  const { space } = useHeld()
  const spacesOfTask = useSpacesOfTask()
  const follows = useApp((state) => followsSpaces(state, node))
  const started = useApp((state) => state.computerTasks[node] ?? NO_TASKS)
  return space === null ? started : started.filter((task) => spacesOfTask(task, follows).includes(space.id))
}

/** The tasks `started` by this page, then those `listing` runs, which a reload left unnamed. */
function tasksOf(started: LaunchedTask[], listing: Computer[]): LaunchedTask[] {
  const listed = listing
    .filter((computer) => computer.lifecycle?.task && !started.some((task) => task.id === computer.id))
    .map((computer): LaunchedTask => ({ id: computer.id, name: computer.name, command: "", deadline: computer.lifecycle?.deadline_ms ?? null }))
  return [...started, ...listed]
}

const idOf = ({ id }: Computer) => id

/** Tells whether a computer can be chosen for the actions on many: created, not running a task, not held by a transfer, and
 * not one that another space shares with the space of the page. */
function useChoosable(): (computer: Computer) => boolean {
  const { sharedIn } = useHeld()
  return (computer) => computer.state !== "creating" && !computer.lifecycle?.task && !fenced(computer) && !sharedIn("computer", computer.id)
}

const keysOf = (node: NodeId, computers: Computer[]) => computers.map(({ id }) => chosenKey({ node, id }))

/** What every machine's list shares: the selection, dragging chosen rows onto another machine's heading, and what the menu
 * of a row offers to do with the space of its computer. */
interface ListSelection extends ReturnType<typeof useMachineSelection> {
  drag?: (node: NodeId, computer: Computer) => RowDrag
  inSpaces: ItemMenu["actions"]
}

/** An update the dialog asks for: of computers on one machine, null while it shows the job, or of picks on many. */
type UpdateOpen = { node: NodeId; request: UpdateRequest | null } | { picks: FleetPick[] }

function ComputerList({ node, listing, failed = [], images, reachable, selection }: { node: NodeId; listing: Computer[]; failed?: FailedCreate[]; images: ComputerImage[] | null; reachable: boolean; selection?: ListSelection }) {
  const started = useStartedTasks(node)
  const choosable = useChoosable()
  const tasks = reachable ? tasksOf(started, listing) : []
  const section = keysOf(node, listing.filter(choosable))
  const rowSelection = (computer: Computer): RowSelection | undefined => {
    if (!selection || !choosable(computer)) return undefined
    const key = chosenKey({ node, id: computer.id })
    return { chosen: selection.selection.keys.has(key), pick: (extend) => selection.pick(section, key, extend) }
  }
  return (
    <ul className="flex flex-col gap-2" data-testid="computers">
      {tasks.map((task) => <TaskCard key={task.id} node={node} task={task} computer={listing.find((computer) => computer.id === task.id)} />)}
      {listing.filter((computer) => !tasks.some((task) => task.id === computer.id)).map((computer) => (
        <ComputerCard key={computer.name} node={node} computer={computer} images={images} reachable={reachable} inSpaces={selection?.inSpaces("computer", computer.id) ?? []} selection={rowSelection(computer)} drag={selection?.drag && choosable(computer) ? selection.drag(node, computer) : undefined} />
      ))}
      {failed.map((create) => <FailedCreateCard key={create.name} node={node} failed={create} images={images} />)}
    </ul>
  )
}

/** `node`'s computers, read while it is linked, and as last listed, offering nothing, while it is `offline`. */
function MachineComputers({ node, offline, unavailable, selection, updating, update }: { node: NodeId; offline: boolean; unavailable: string; selection: ListSelection; updating: boolean; update: (request: UpdateRequest | null) => void }) {
  const { space, pick } = useHeld()
  const choosable = useChoosable()
  const { listing: every, error, runtime, runtimeError, images } = useNodeComputers(node, !offline)
  const listing = every && pick("computer", every, idOf)
  useWatchTemplates(node, !offline && listing?.some((computer) => kindOf(computer) !== "independent") === true)
  useNodeFirewalls(node, !offline && listing !== null && listing.length > 0)
  const refresh = useApp((state) => state.refreshComputers)
  const retry = () => void refresh(node)
  const newComputer = useNewComputer()
  const installed = runtime?.installed ?? false
  const failed = (runtime?.failed ?? []).filter(({ space: into = GENERAL }) => space === null || into === space.id)
  const hasTasks = useStartedTasks(node).length > 0
  const machine = useApp((state) => machineLabel(state, node))
  const available = useComputerUpdate(node, !offline && listing !== null && installed)
  const dismissUpdate = useApp((state) => state.dismissComputerUpdate)
  const chosenFrom = (listing ?? []).filter(choosable)
  const section = keysOf(node, chosenFrom)
  const keys = selectionKeys(selection, section)
  if (offline) {
    return (
      <>
        <Notice tone="warning" data-testid="computers-offline">{listing === null ? OFFLINE_UNLISTED : OFFLINE_LISTED}</Notice>
        {listing && listing.length > 0 && <ComputerList node={node} listing={listing} images={images} reachable={false} />}
      </>
    )
  }
  if (error?.reason === UNAVAILABLE) return <EmptyState icon={MonitorIcon} data-testid="computers-unavailable">{unavailable}</EmptyState>
  return (
    <>
      {error && <FailedRead refusal={error} retry={retry} data-testid="computers-failed" />}
      {runtimeError && <FailedRead refusal={runtimeError} retry={retry} data-testid="computers-runtime-failed" />}
      {runtime && <RuntimeCard node={node} runtime={runtime} />}
      {listing === null && !error && <p role="status" className="text-sm text-muted-foreground">{LOADING_COMPUTERS}</p>}
      {listing?.length === 0 && failed.length === 0 && !hasTasks && installed && (
        <div className="flex flex-col items-start gap-1">
          <ActionCard title={NEW_COMPUTER} detail={NO_COMPUTERS} onClick={() => newComputer(node)} data-testid="computers-empty" />
          <HowComputersWork />
        </div>
      )}
      {listing && (listing.length + failed.length > 0 || hasTasks) && (
        <div className="flex flex-col gap-2" onKeyDown={keys}>
          {available && !updating && <UpdateBanner update={available} show={() => update(null)} dismiss={() => dismissUpdate(node)} />}
          {section.length > 0 && <MachineBar label={selectAllComputers(machine)} section={section} selection={selection.selection} chooseAll={(on) => selection.chooseAll(section, on)} updateAll={() => update({ names: space && chosenFrom.map(({ name }) => name) })} />}
          <ComputerList node={node} listing={listing} failed={failed} images={images} reachable selection={selection} />
        </div>
      )}
    </>
  )
}

/** One machine's computers under its name and mark. While rows of another machine are dragged, the heading takes them
 * and `drop` moves them here. */
function MachineSection({ node, selection, updating, update, drop }: { node: NodeId; selection: ListSelection; updating: boolean; update: (request: UpdateRequest | null) => void; drop: (() => void) | null }) {
  const label = useApp((state) => machineLabel(state, node))
  const offline = useApp((state) => nodeOffline(state, node))
  const [over, setOver] = useState(false)
  const target = drop !== null && !offline
  const dropHandlers = target ? {
    onDragOver: (event: DragEvent) => {
      event.preventDefault()
      event.dataTransfer.dropEffect = "move"
      setOver(true)
    },
    onDragLeave: (event: DragEvent) => {
      if (!(event.relatedTarget instanceof Node && event.currentTarget.contains(event.relatedTarget))) setOver(false)
    },
    onDrop: (event: DragEvent) => {
      event.preventDefault()
      setOver(false)
      drop()
    },
  } : {}
  return (
    <section className="flex min-w-0 flex-col gap-2" data-testid="computers-machine" data-node={node} data-offline={offline}>
      <StickyStack
        className="-mx-4 -mt-1.5 -mb-1.25 px-4 pt-1.5 pb-1"
        header={
          <h2
            className={`flex items-center gap-1.5 rounded-md text-sm font-medium ${target ? `-m-1.5 border border-dashed p-1.5 ${over ? "border-primary bg-primary/5" : "border-muted-foreground/40"}` : ""}`}
            data-testid="computers-machine-heading"
            data-drop={target || undefined}
            {...dropHandlers}
          >
            <MachineMark node={node} className="size-3.5" />
            {label}
            {offline && <StatusPill size="sm" tone="warn" label={OFFLINE} />}
            {target && <span className="ml-auto text-xs font-normal text-muted-foreground">{DROP_TO_MOVE}</span>}
          </h2>
        }
      >
        <MachineComputers node={node} offline={offline} unavailable={NO_MACHINE_SERVICE} selection={selection} updating={updating} update={update} />
      </StickyStack>
    </section>
  )
}

/** The computers of every machine, with one selection across them all, the bar of actions on what it chose, and the
 * dialogs those actions open. The page of a space leaves out a machine that has none there and takes none for it. */
function ComputersTab({ machines, grouped }: { machines: NodeId[]; grouped: boolean }) {
  const phone = usePhoneLayout()
  const { space, pick, shows } = useHeld()
  const choosable = useChoosable()
  const menu = useItemMenu()
  const every = useApp(useShallow((state) => machines.map((node) => nodeComputers(state, node).listing)))
  const offline = useApp(useShallow((state) => machines.map((node) => nodeOffline(state, node))))
  const follows = useApp(useShallow((state) => machines.map((node) => followsSpaces(state, node))))
  const listings = every.map((listing) => listing && pick("computer", listing, idOf))
  const spacesOfTask = useSpacesOfTask()
  const started = useApp(useShallow((state) => machines.map((node) => state.computerTasks[node] ?? NO_TASKS)))
  const failed = useApp(useShallow((state) => machines.map((node) => nodeComputers(state, node).runtime?.failed)))
  const reachable = [...machines.keys()].filter((index) => every[index] && !offline[index])
  const tasks = reachable.flatMap((index) => started[index]!.map((task) => ({ id: task.id, spaces: spacesOfTask(task, follows[index]!) })))
  const ids = every.flatMap((listing) => (listing ?? []).map(idOf))
  const rows = [
    ...useSpacesOf("computer", ids).filter((_, index) => !tasks.some(({ id }) => id === ids[index])),
    ...tasks.map(({ spaces }) => spaces),
    ...reachable.flatMap((index) => (failed[index] ?? []).map((create) => askedIn(create, follows[index]!))),
  ]
  const isShown = (index: number) => space === null || follows[index]! || (listings[index] ?? []).length > 0
  useWatchedComputers(machines.filter((_, index) => !isShown(index) && !offline[index]))
  const haveAnswered = useApp((state) => machines.every((node, index) => every[index] !== null || offline[index] || nodeComputers(state, node).error?.reason === UNAVAILABLE))
  const items = useApp((state) => state.spaceItems?.items) ?? []
  const areAway = space !== null && haveAnswered && listings.every((listing) => !listing?.length) && items.some(({ kind, item }) => kind === "computer" && shows(kind, item))
  const selection = useMachineSelection(machines.flatMap((node, index) => (offline[index] ? [] : keysOf(node, (listings[index] ?? []).filter(choosable)))))
  const labels = useApp(useShallow((state) => machines.map((node) => machineLabel(state, node))))
  const chosen: ChosenComputer[] = machines.flatMap((node, index) => (listings[index] ?? [])
    .filter((computer) => selection.selection.keys.has(chosenKey({ node, id: computer.id })))
    .map((computer) => ({ node, machine: labels[index] ?? null, computer })))
  const [updating, setUpdating] = useState<UpdateOpen | null>(null)
  const [transfer, setTransfer] = useState<TransferRequest | null>(null)
  const [dragging, setDragging] = useState<{ node: NodeId; key: string } | null>(null)
  const picks = (items: readonly ChosenComputer[]) => items.map(({ node, computer }) => ({ node, id: computer.id }))
  const drag = (node: NodeId, computer: Computer): RowDrag => ({
    start: (event) => {
      event.dataTransfer.effectAllowed = "move"
      event.dataTransfer.setData("text/plain", computer.name)
      setDragging({ node, key: chosenKey({ node, id: computer.id }) })
    },
    end: () => setDragging(null),
  })
  const dropOn = (to: NodeId) => {
    if (dragging === null) return
    const dragged = selection.selection.keys.has(dragging.key) ? picks(chosen) : [chosenOf(dragging.key)]
    const going = dragged.filter((pick) => pick.node !== to)
    setDragging(null)
    if (going.length > 0) setTransfer({ mode: "move", picks: going, to })
  }
  const listSelection: ListSelection = { ...selection, ...(grouped && !phone && { drag }), inSpaces: menu.actions }
  const update = () => {
    const nodes = new Set(chosen.map((item) => item.node))
    const [only] = nodes
    if (nodes.size > 1 || only === undefined) setUpdating({ picks: picks(chosen) })
    else setUpdating({ node: only, request: { names: chosen.map(({ computer }) => computer.name) } })
  }
  const updateOn = (node: NodeId) => (request: UpdateRequest | null) => setUpdating({ node, request })
  const updatingOn = (node: NodeId) => updating !== null && "node" in updating && updating.node === node
  return (
    <>
      <section aria-label={COMPUTERS_TITLE} tabIndex={-1} onFocus={menu.keepFocus} className={`flex flex-col outline-none ${grouped ? "gap-6" : "gap-4"}`}>
        {areAway && <p className="text-sm text-muted-foreground" data-testid="computers-away">{COMPUTERS_AWAY}</p>}
        {grouped ? machines.filter((_, index) => isShown(index)).map((node) => (
          <MachineSection key={node} node={node} selection={listSelection} updating={updatingOn(node)} update={updateOn(node)} drop={dragging !== null && dragging.node !== node ? () => dropOn(node) : null} />
        )) : (
          <MachineComputers node={SELF_NODE} offline={false} unavailable={NO_SERVICE} selection={listSelection} updating={updatingOn(SELF_NODE)} update={updateOn(SELF_NODE)} />
        )}
      </section>
      <PageFoot rows={rows} />
      {chosen.length > 0 && (
        <ComputersBulkBar
          chosen={chosen}
          update={update}
          move={() => setTransfer({ mode: "move", picks: picks(chosen) })}
          copy={() => setTransfer({ mode: "copy", picks: picks(chosen) })}
          clear={selection.clear}
        />
      )}
      {updating !== null && ("picks" in updating
        ? <FleetUpdateDialog picks={updating.picks} close={() => setUpdating(null)} />
        : <UpdateDialog node={updating.node} machine={labels[machines.indexOf(updating.node)] ?? null} request={updating.request} close={() => setUpdating(null)} />)}
      {transfer && <TransferSheet request={transfer} started={selection.clear} close={() => setTransfer(null)} />}
      {menu.dialogs}
    </>
  )
}

const TABS = [["computers", COMPUTERS_TAB], [TEMPLATES_TAB, TEMPLATES], [FIREWALLS_TAB, FIREWALLS]] as const

/** The computers of the server's own node and of each machine linked to it, grouped by machine once any is linked, the
 * kernel's consent card while a machine's is missing, and the New computer dialog, which the address opens. The page of a
 * space has no templates and firewalls, and makes computers only on machines that follow the spaces. */
export function ComputersPage() {
  const { space } = useHeld()
  const machines = useApp(useShallow(everyMachine))
  const creatableNow = useApp(useShallow((state) => creatable(state).filter((node) => space === null || followsSpaces(state, node))))
  const templatableNow = useApp(useShallow(templatable))
  const serverRuns = useApp((state) => nodeComputers(state, SELF_NODE).error?.reason !== UNAVAILABLE)
  const router = useRouter()
  const openTemplate = useOpenTemplate()
  const search = useRouterState({ select: (state) => computersSearch(state.location.search) })
  const tab = space === null ? search.tab : undefined
  const templates = tab === TEMPLATES_TAB
  const firewalls = tab === FIREWALLS_TAB
  const show = (next: ComputersSearch) => void router.navigate({ to: ".", search: next, replace: true })
  const showCreate = (open: boolean) => show({ ...(templates && { tab: TEMPLATES_TAB }), ...(open && { create: true }) })
  const showDisposable = (open: boolean) => show(open ? { disposable: true } : {})
  const grouped = machines.length > 1
  const makeable = templates ? templatableNow : creatableNow
  const transferShown = useApp((state) => state.transferShown)
  useComputerTransfers()
  return (
    <ScopedPage id="computers">
      <PageHeader
        title={COMPUTERS_TITLE}
        topic="computers"
        description={COMPUTERS_DETAIL}
        actions={
          <>
            <TransferPill />
            {(grouped || serverRuns) && !firewalls && (
            <>
              {!templates && (
                <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" disabled={creatableNow.length === 0} onClick={() => showDisposable(true)} data-testid="disposable-new">
                  <TimerIcon aria-hidden />
                  {START_DISPOSABLE}
                </Button>
              )}
              <Button size="sm" className="pointer-coarse:min-h-11" disabled={makeable.length === 0} onClick={() => showCreate(true)} data-testid={templates ? "template-new" : "computer-new"}>
                <PlusIcon aria-hidden />
                {templates ? NEW_TEMPLATE : NEW_COMPUTER}
              </Button>
            </>
            )}
          </>
        }
      />
      {(grouped || serverRuns) && space === null && (
        <Tabs value={tab ?? "computers"} onValueChange={(value) => show(computersSearch({ tab: value }))}>
          <TabsList variant="line" className="h-10 pointer-coarse:h-11">
            {TABS.map(([value, label]) => <TabsTrigger key={value} value={value} className="pointer-coarse:min-h-11" data-testid={`computers-tab-${value}`}>{label}</TabsTrigger>)}
          </TabsList>
        </Tabs>
      )}
      {templates ? (
        <TemplatesTab machines={grouped ? machines : [SELF_NODE]} />
      ) : firewalls ? (
        <FirewallsTab machines={grouped ? machines : [SELF_NODE]} editing={search.profile} edit={(profile) => show({ tab: FIREWALLS_TAB, ...(profile !== undefined && { profile }) })} />
      ) : (
        <ComputersTab machines={grouped ? machines : [SELF_NODE]} grouped={grouped} />
      )}
      {search.create && !tab && creatableNow.length > 0 && <CreateComputerDialog machines={creatableNow} on={search.node} close={() => showCreate(false)} />}
      {search.disposable && !tab && creatableNow.length > 0 && <StartDisposableSheet machines={creatableNow} close={() => showDisposable(false)} />}
      {transferShown && <TransferDialog />}
      {search.create && templates && templatableNow.length > 0 && <NewTemplateDialog machines={templatableNow} on={search.node} close={() => showCreate(false)} created={openTemplate} />}
    </ScopedPage>
  )
}
