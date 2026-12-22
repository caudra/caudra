import { useState, type KeyboardEvent } from "react"
import { useRouter, useRouterState } from "@tanstack/react-router"
import { MonitorIcon, PlusIcon, TimerIcon } from "lucide-react"
import { useShallow } from "zustand/react/shallow"

import { UNAVAILABLE, type Computer, type ComputerImage, type FailedCreate } from "@/computers/api"
import { FIREWALLS } from "@/computers/firewall"
import { START_DISPOSABLE, type LaunchedTask } from "@/computers/launches"
import { COMPUTERS_TAB, kindOf, NEW_TEMPLATE, TEMPLATES } from "@/computers/templates"
import { COMPUTERS_TITLE } from "@/computers/text"
import { docsAddress } from "@/docs/address"
import { useNodeComputers, useWatchTemplates } from "@/headless/use-computers"
import { useComputerUpdate } from "@/headless/use-computer-updates"
import { useNodeFirewalls } from "@/headless/use-firewalls"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { machineLabel, nodeComputers, nodeOffline, remoteMachines, useApp, type AppState } from "@/store"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Tabs, TabsList, TabsTrigger } from "#web/components/ui/tabs"
import { useDocsNavigation } from "#web/docs/navigation"
import topics from "#web/docs/topics.json"
import { PageHeader } from "#web/fleet/layout"
import { isTextField } from "#web/lib/soft-keyboard"
import { MachineMark } from "#web/nodes/machine-mark"
import { computersSearch, COMPUTERS_PATH, FIREWALLS_TAB, TEMPLATES_TAB, useOpenTemplate, type ComputersSearch } from "./address"
import { ComputerCard, OFFLINE, OFFLINE_LISTED, OFFLINE_UNLISTED } from "./computer-card"
import { ComputersBulkBar, MachineBar } from "./computer-selection"
import { NEW_COMPUTER } from "./create-dialog"
import { FirewallsTab } from "./firewalls-tab"
import { CreateComputerDialog } from "./new-computer-dialog"
import { FailedCreateCard, FailedRead, RuntimeCard } from "./parts"
import { NewTemplateDialog } from "./template-dialogs"
import { StartDisposableSheet } from "./start-disposable"
import { TaskCard } from "./task-card"
import { TemplatesTab } from "./templates-tab"
import { UpdateBanner, UpdateDialog, type UpdateRequest } from "./update-dialog"

export { DESKTOP, OFFLINE, OFFLINE_LISTED, OFFLINE_UNLISTED } from "./computer-card"

export const COMPUTERS_DETAIL = "Virtual machines on this server and the machines linked to it. Each has its own disk and terminals, and you and your agents share them."
export const NO_COMPUTERS = "No computers yet. Create one to get a Linux machine separate from this server."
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
const NO_CHOICE: ReadonlySet<string> = new Set()
const SELECT_ALL_KEY = "a"

/** The tasks this page started on `node`, then those it lists that run one, which a reload left unnamed. */
function tasksOf(started: LaunchedTask[], listing: Computer[]): LaunchedTask[] {
  const listed = listing
    .filter((computer) => computer.lifecycle?.task && !started.some((task) => task.id === computer.id))
    .map((computer): LaunchedTask => ({ id: computer.id, name: computer.name, command: "", deadline: computer.lifecycle?.deadline_ms ?? null }))
  return [...started, ...listed]
}

/** The computers chosen for the actions on many, and how to choose one. */
interface ListSelection {
  chosen: ReadonlySet<string>
  choose: (id: string, on: boolean) => void
}

/** Whether a computer can be chosen for the actions on many: created, and not running a task. */
function choosable(computer: Computer): boolean {
  return computer.state !== "creating" && !computer.lifecycle?.task
}

function ComputerList({ node, listing, failed = [], images, reachable, selection }: { node: NodeId; listing: Computer[]; failed?: FailedCreate[]; images: ComputerImage[] | null; reachable: boolean; selection?: ListSelection }) {
  const started = useApp((state) => state.computerTasks[node] ?? NO_TASKS)
  const tasks = reachable ? tasksOf(started, listing) : []
  const rowSelection = (computer: Computer) => selection && choosable(computer) ? { chosen: selection.chosen.has(computer.id), choose: (on: boolean) => selection.choose(computer.id, on) } : undefined
  return (
    <ul className="flex flex-col gap-2" data-testid="computers">
      {tasks.map((task) => <TaskCard key={task.id} node={node} task={task} computer={listing.find((computer) => computer.id === task.id)} />)}
      {listing.filter((computer) => !tasks.some((task) => task.id === computer.id)).map((computer) => <ComputerCard key={computer.name} node={node} computer={computer} images={images} reachable={reachable} selection={rowSelection(computer)} />)}
      {failed.map((create) => <FailedCreateCard key={create.name} node={node} failed={create} images={images} />)}
    </ul>
  )
}

/** `node`'s computers, read while it is linked, and as last listed, offering nothing, while it is `offline`. */
function MachineComputers({ node, offline, unavailable }: { node: NodeId; offline: boolean; unavailable: string }) {
  const { listing, error, runtime, runtimeError, images } = useNodeComputers(node, !offline)
  useWatchTemplates(node, !offline && listing?.some((computer) => kindOf(computer) !== "independent") === true)
  useNodeFirewalls(node, !offline && listing !== null && listing.length > 0)
  const refresh = useApp((state) => state.refreshComputers)
  const retry = () => void refresh(node)
  const installed = runtime?.installed ?? false
  const failed = runtime?.failed ?? []
  const hasTasks = useApp((state) => (state.computerTasks[node] ?? NO_TASKS).length > 0)
  const machine = useApp((state) => machineLabel(state, node))
  const update = useComputerUpdate(node, !offline && listing !== null && installed)
  const dismissUpdate = useApp((state) => state.dismissComputerUpdate)
  const [chosen, setChosen] = useState<ReadonlySet<string>>(NO_CHOICE)
  /** The update the dialog asks for, null while it shows the job, absent while closed. */
  const [updating, setUpdating] = useState<UpdateRequest | null | undefined>(undefined)
  const selectable = listing?.filter(choosable) ?? []
  const chosenNow = selectable.filter((computer) => chosen.has(computer.id))
  const choose = (id: string, on: boolean) => {
    const next = new Set(chosen)
    if (on) next.add(id)
    else next.delete(id)
    setChosen(next)
  }
  const keys = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.defaultPrevented || !(event.target instanceof Element) || !event.currentTarget.contains(event.target) || isTextField(event.target)) return
    if (event.key === "Escape" && chosenNow.length > 0) {
      event.preventDefault()
      setChosen(NO_CHOICE)
    } else if (event.key.toLowerCase() === SELECT_ALL_KEY && (event.metaKey || event.ctrlKey) && !event.altKey && !event.shiftKey && selectable.length > 0) {
      event.preventDefault()
      setChosen(new Set(selectable.map((computer) => computer.id)))
    }
  }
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
      {listing?.length === 0 && failed.length === 0 && !hasTasks && installed && <EmptyState icon={MonitorIcon} action={<HowComputersWork />} data-testid="computers-empty">{NO_COMPUTERS}</EmptyState>}
      {listing && (listing.length + failed.length > 0 || hasTasks) && (
        <div className="flex flex-col gap-2" onKeyDown={keys}>
          {update && updating === undefined && <UpdateBanner update={update} show={() => setUpdating(null)} dismiss={() => dismissUpdate(node)} />}
          {selectable.length > 0 && <MachineBar machine={machine} computers={selectable} chosen={chosen} choose={setChosen} updateAll={() => setUpdating({ names: null })} />}
          <ComputerList node={node} listing={listing} failed={failed} images={images} reachable selection={{ chosen, choose }} />
          {chosenNow.length > 0 && <ComputersBulkBar node={node} chosen={chosenNow} update={() => setUpdating({ names: chosenNow.map((computer) => computer.name) })} clear={() => setChosen(NO_CHOICE)} />}
        </div>
      )}
      {updating !== undefined && <UpdateDialog node={node} machine={machine} request={updating} close={() => setUpdating(undefined)} />}
    </>
  )
}

/** One machine's computers under its name and mark. */
function MachineSection({ node }: { node: NodeId }) {
  const label = useApp((state) => machineLabel(state, node))
  const offline = useApp((state) => nodeOffline(state, node))
  return (
    <section className="flex min-w-0 flex-col gap-2" data-testid="computers-machine" data-node={node} data-offline={offline}>
      <h2 className="flex items-center gap-1.5 text-sm font-medium">
        <MachineMark node={node} className="size-3.5" />
        {label}
        {offline && <StatusPill size="sm" tone="warn" label={OFFLINE} />}
      </h2>
      <MachineComputers node={node} offline={offline} unavailable={NO_MACHINE_SERVICE} />
    </section>
  )
}

/** The server's own node, then each machine linked to it. */
function machinesOf(state: AppState): NodeId[] {
  return [SELF_NODE, ...remoteMachines(state).map((machine) => machine.id)]
}

/** The machines a computer may be created on now: linked, and with the kernel installed. */
function creatable(state: AppState): NodeId[] {
  return machinesOf(state).filter((node) => !nodeOffline(state, node) && nodeComputers(state, node).runtime?.installed === true)
}

/** The machines a template may be made on now: those a computer may be created on, which answered templates. */
function templatable(state: AppState): NodeId[] {
  return creatable(state).filter((node) => nodeComputers(state, node).templates?.state === "ready")
}

const TABS = [["computers", COMPUTERS_TAB], [TEMPLATES_TAB, TEMPLATES], [FIREWALLS_TAB, FIREWALLS]] as const

/** The computers of the server's own node and of each machine linked to it, grouped by machine once any is linked, the
 * kernel's consent card while a machine's is missing, and the New computer dialog, which the address opens. */
export function ComputersPage() {
  const machines = useApp(useShallow(machinesOf))
  const creatableNow = useApp(useShallow(creatable))
  const templatableNow = useApp(useShallow(templatable))
  const serverRuns = useApp((state) => nodeComputers(state, SELF_NODE).error?.reason !== UNAVAILABLE)
  const router = useRouter()
  const openTemplate = useOpenTemplate()
  const search = useRouterState({ select: (state) => computersSearch(state.location.search) })
  const templates = search.tab === TEMPLATES_TAB
  const firewalls = search.tab === FIREWALLS_TAB
  const show = (next: ComputersSearch) => void router.navigate({ to: COMPUTERS_PATH, search: next, replace: true })
  const showCreate = (open: boolean) => show({ ...(templates && { tab: TEMPLATES_TAB }), ...(open && { create: true }) })
  const showDisposable = (open: boolean) => show(open ? { disposable: true } : {})
  const grouped = machines.length > 1
  const makeable = templates ? templatableNow : creatableNow
  return (
    <>
      <PageHeader
        title={COMPUTERS_TITLE}
        topic="computers"
        description={COMPUTERS_DETAIL}
        actions={
          (grouped || serverRuns) && !firewalls && (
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
          )
        }
      />
      {(grouped || serverRuns) && (
        <Tabs value={search.tab ?? "computers"} onValueChange={(value) => show(computersSearch({ tab: value }))}>
          <TabsList variant="line" className="h-10 pointer-coarse:h-11">
            {TABS.map(([value, label]) => <TabsTrigger key={value} value={value} className="pointer-coarse:min-h-11" data-testid={`computers-tab-${value}`}>{label}</TabsTrigger>)}
          </TabsList>
        </Tabs>
      )}
      {templates ? (
        <TemplatesTab machines={grouped ? machines : [SELF_NODE]} />
      ) : firewalls ? (
        <FirewallsTab machines={grouped ? machines : [SELF_NODE]} editing={search.profile} edit={(profile) => show({ tab: FIREWALLS_TAB, ...(profile !== undefined && { profile }) })} />
      ) : grouped ? (
        <div className="flex flex-col gap-6">{machines.map((node) => <MachineSection key={node} node={node} />)}</div>
      ) : (
        <MachineComputers node={SELF_NODE} offline={false} unavailable={NO_SERVICE} />
      )}
      {search.create && !search.tab && creatableNow.length > 0 && <CreateComputerDialog machines={creatableNow} close={() => showCreate(false)} />}
      {search.disposable && !search.tab && creatableNow.length > 0 && <StartDisposableSheet machines={creatableNow} close={() => showDisposable(false)} />}
      {search.create && templates && templatableNow.length > 0 && <NewTemplateDialog machines={templatableNow} close={() => showCreate(false)} created={openTemplate} />}
    </>
  )
}
