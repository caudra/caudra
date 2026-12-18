import { lazy, Suspense, useState } from "react"
import { Link, useNavigate, useParams } from "@tanstack/react-router"
import { ArrowLeftIcon, MonitorIcon, PanelTopIcon, SquareTerminalIcon, XIcon } from "lucide-react"

import type { Computer, ComputerImage } from "@/computers/api"
import { creatorText, desktopText, imageText, isRunning, resourcesText } from "@/computers/text"
import { useComputerLogs, useComputerTerminals, useNodeComputers } from "@/headless/use-computers"
import { nodeIdSchema, type NodeId } from "@/lib/node"
import { machineLabel, nodeOffline, useApp } from "@/store"
import { NO_STATUS, terminalKey } from "@/store/terminals"
import { terminalName, type TerminalInfo } from "@/terminal/api"
import { When } from "#web/apps/manage/parts"
import { DetailList, DetailRow } from "#web/components/surfaces/details"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { RefreshButton } from "#web/components/surfaces/panel-header"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "#web/components/ui/tabs"
import { formatTime } from "@/devices/text"
import { PageHeader } from "#web/fleet/layout"
import { INLINE_MARK } from "#web/hub-provider-accounts/manage-nodes"
import { MachineMark } from "#web/nodes/machine-mark"
import { COMPUTERS_PATH, useOpenComputerDesktop, useShowCenterTab } from "./address"
import { ComputerActions, ComputerStatePill, FailedRead } from "./parts"

export const ALL_COMPUTERS = "All computers"
export const TERMINALS = "Terminals"
export const LOGS = "Logs"
export const DETAILS = "Details"
export const NO_TERMINALS = "No terminals open in this computer."
export const NOT_RUNNING = "Start the computer to open a terminal in it."
export const SHOW = "Show"
export const EXITED = "Exited"
export const NO_OUTPUT = "No output yet."
export const LOADING_LOGS = "Loading logs…"
export const LOGS_TRUNCATED = "Only the end of the output is shown."
export const LOADING_COMPUTER = "Loading the computer…"
export const DESKTOP = "Desktop"
export const DESKTOP_NOT_RUNNING = "Start the computer to see its desktop."
export const DESKTOP_STARTING = "The desktop is starting."
export const OPEN_IN_TAB = "Open in a tab"
export const OFFLINE_DETAIL = "This machine is offline. The computer shows as last listed, and you can use it once the machine reconnects."
export const OFFLINE_UNLISTED_DETAIL = "This machine is offline. The computer shows here once the machine reconnects."
const LOADING_DESKTOP = "Loading the desktop…"

const DesktopView = lazy(() => import("./desktop-view").then((module) => ({ default: module.DesktopView })))

export function closeTerminalLabel(id: number): string {
  return `Close terminal ${id}`
}

export function noComputer(name: string): string {
  return `No computer named ${name}.`
}

function TerminalRow({ node, terminal }: { node: NodeId; terminal: TerminalInfo }) {
  const status = useApp((state) => state.terminalStatus[terminalKey(terminal.id, node)]) ?? NO_STATUS
  const open = useApp((state) => state.openCenterTab)
  const closeTerminal = useApp((state) => state.closeTerminal)
  const showTab = useShowCenterTab()
  const [failure, setFailure] = useState<string | null>(null)
  const show = () => {
    open({ kind: "terminal", id: terminal.id, node }, { focus: true })
    showTab()
  }
  const close = async () => {
    setFailure(null)
    setFailure(await closeTerminal(terminal.id, node))
  }
  return (
    <ListCard
      icon={SquareTerminalIcon}
      title={status.title ?? terminalName(terminal.id)}
      onOpen={show}
      wholeCard
      pills={terminal.exited && <StatusPill size="sm" tone="muted" label={EXITED} />}
      meta={<span className="font-mono break-all">{status.cwd ?? terminal.cwd}</span>}
      aside={
        <>
          <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={show}>
            <PanelTopIcon aria-hidden />
            {SHOW}
          </Button>
          <Button size="icon-sm" variant="ghost" className="pointer-coarse:size-11" aria-label={closeTerminalLabel(terminal.id)} onClick={() => void close()} data-testid="computer-terminal-close">
            <XIcon />
          </Button>
        </>
      }
      data-testid="computer-terminal"
      data-terminal={terminal.id}
    >
      {failure && <Notice tone="danger" role="alert" className="mt-1" data-testid="computer-terminal-close-failed">{failure}</Notice>}
    </ListCard>
  )
}

function TerminalsSection({ node, computer }: { node: NodeId; computer: Computer }) {
  const terminals = useComputerTerminals(node, computer.name)
  if (terminals.length === 0) return <EmptyState compact icon={SquareTerminalIcon}>{isRunning(computer) ? NO_TERMINALS : NOT_RUNNING}</EmptyState>
  return <ul className="flex flex-col gap-2" data-testid="computer-terminals">{terminals.map((terminal) => <TerminalRow key={terminal.id} node={node} terminal={terminal} />)}</ul>
}

function DesktopSection({ node, computer }: { node: NodeId; computer: Computer }) {
  const openDesktop = useOpenComputerDesktop()
  if (!isRunning(computer)) return <EmptyState compact icon={MonitorIcon}>{DESKTOP_NOT_RUNNING}</EmptyState>
  if (computer.desktop?.state === "starting") return <EmptyState compact icon={MonitorIcon}>{DESKTOP_STARTING}</EmptyState>
  if (computer.desktop?.state === "failed") return <Notice tone="danger" role="alert">{desktopText(computer)}</Notice>
  return (
    <div className="flex flex-col gap-2">
      <Button size="sm" variant="outline" className="self-end pointer-coarse:min-h-11" onClick={() => openDesktop(node, computer.name)} data-testid="computer-desktop-open">
        <PanelTopIcon aria-hidden />
        {OPEN_IN_TAB}
      </Button>
      <div className="flex h-[70vh] min-h-64 flex-col overflow-hidden rounded-lg border">
        <Suspense fallback={<p role="status" className="p-3 text-sm text-muted-foreground">{LOADING_DESKTOP}</p>}>
          <DesktopView node={node} name={computer.name} />
        </Suspense>
      </div>
    </div>
  )
}

function LogsSection({ node, name }: { node: NodeId; name: string }) {
  const { view, reload } = useComputerLogs(node, name)
  return (
    <div className="flex flex-col gap-2">
      <div className="flex items-center gap-2">
        {view.state === "ready" && view.logs.truncated && <span className="text-xs text-muted-foreground">{LOGS_TRUNCATED}</span>}
        <span className="ml-auto">
          <RefreshButton refresh={reload} busy={view.state === "loading"} testId="computer-logs-refresh" />
        </span>
      </div>
      {view.state === "loading" && <p role="status" className="text-sm text-muted-foreground">{LOADING_LOGS}</p>}
      {view.state === "failed" && <Notice tone="danger" role="alert">{view.message}</Notice>}
      {view.state === "ready" && (
        view.logs.output === "" ? (
          <EmptyState compact>{NO_OUTPUT}</EmptyState>
        ) : (
          <pre className="max-h-[60vh] overflow-auto rounded-lg border bg-muted/40 p-3 font-mono text-xs whitespace-pre-wrap break-all" data-testid="computer-logs">{view.logs.output}</pre>
        )
      )}
    </div>
  )
}

function DetailsSection({ computer, images }: { computer: Computer; images: ComputerImage[] | null }) {
  const { capabilities } = computer
  return (
    <DetailList testId="computer-details">
      <DetailRow name="Image">{imageText(computer, images)}</DetailRow>
      <DetailRow name="Reference"><code className="break-all">{computer.image}</code></DetailRow>
      {computer.image_digest && <DetailRow name="Digest"><code className="break-all">{computer.image_digest}</code></DetailRow>}
      <DetailRow name="Resources">{`${resourcesText(computer)} · ${computer.disk_gib} GiB disk`}</DetailRow>
      <DetailRow name="Network">{computer.network === "public" ? "Internet, not this machine's network" : "None"}</DetailRow>
      <DetailRow name="Desktop">{desktopText(computer)}</DetailRow>
      {capabilities.user && <DetailRow name="User">{capabilities.user}</DetailRow>}
      {computer.project && <DetailRow name="Project">{computer.project}</DetailRow>}
      <DetailRow name="Created">{`${formatTime(computer.created_ms)} · ${creatorText(computer.created_by).toLowerCase()}`}</DetailRow>
      <DetailRow name="Last used"><When at={computer.used_ms} /></DetailRow>
      <DetailRow name="ID"><code className="break-all">{computer.id}</code></DetailRow>
    </DetailList>
  )
}

/** Computer `name` on `node`: its state and actions, its terminals, its desktop when it has one, the end of its logs, and
 * what it was created with. While `node` is offline, only what it was created with, as last listed. */
export function ComputerDetailPage({ node, name }: { node: NodeId; name: string }) {
  const offline = useApp((state) => nodeOffline(state, node))
  const { listing, error, images } = useNodeComputers(node, !offline)
  const refresh = useApp((state) => state.refreshComputers)
  const navigate = useNavigate()
  const machine = useApp((state) => machineLabel(state, node))
  const computer = listing?.find((listed) => listed.name === name)
  return (
    <>
      <Link to={COMPUTERS_PATH} className="flex items-center gap-1 self-start text-sm text-muted-foreground hover:text-foreground pointer-coarse:min-h-11" data-testid="all-computers">
        <ArrowLeftIcon aria-hidden className="size-4" />
        {ALL_COMPUTERS}
      </Link>
      {offline && <Notice tone="warning" data-testid="computer-offline">{listing === null ? OFFLINE_UNLISTED_DETAIL : OFFLINE_DETAIL}</Notice>}
      {error && !offline && <FailedRead refusal={error} retry={() => void refresh(node)} data-testid="computers-failed" />}
      {listing === null && !error && !offline && <p role="status" className="text-sm text-muted-foreground">{LOADING_COMPUTER}</p>}
      {listing && !computer && <EmptyState data-testid="computer-missing">{noComputer(name)}</EmptyState>}
      {computer && offline && (
        <>
          <PageHeader title={computer.name} topic="computers" description={`${imageText(computer, images)} · ${resourcesText(computer)}`} />
          <DetailsSection computer={computer} images={images} />
        </>
      )}
      {computer && !offline && (
        <>
          <PageHeader
            title={computer.name}
            topic="computers"
            description={`${imageText(computer, images)} · ${resourcesText(computer)}`}
            actions={<ComputerActions node={node} computer={computer} layout="header" removed={() => void navigate({ to: COMPUTERS_PATH })} />}
          />
          <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted-foreground" data-testid="computer-meta">
            <ComputerStatePill computer={computer} />
            {machine && <span><MachineMark node={node} className={INLINE_MARK} />{machine}</span>}
            <span>{creatorText(computer.created_by)}</span>
            <span>Used <When at={computer.used_ms} /></span>
          </div>
          <Tabs defaultValue="terminals">
            <TabsList className="max-w-full justify-start overflow-x-auto pointer-coarse:h-11">
              <TabsTrigger value="terminals">{TERMINALS}</TabsTrigger>
              {computer.capabilities.desktop && <TabsTrigger value="desktop">{DESKTOP}</TabsTrigger>}
              <TabsTrigger value="logs">{LOGS}</TabsTrigger>
              <TabsTrigger value="details">{DETAILS}</TabsTrigger>
            </TabsList>
            <TabsContent value="terminals" className="pt-2"><TerminalsSection node={node} computer={computer} /></TabsContent>
            {computer.capabilities.desktop && <TabsContent value="desktop" className="pt-2"><DesktopSection node={node} computer={computer} /></TabsContent>}
            <TabsContent value="logs" className="pt-2"><LogsSection node={node} name={computer.name} /></TabsContent>
            <TabsContent value="details" className="pt-2"><DetailsSection computer={computer} images={images} /></TabsContent>
          </Tabs>
        </>
      )}
    </>
  )
}

export function ComputerDetailRoute() {
  const params = useParams({ strict: false }) as { node?: string; name?: string }
  const node = nodeIdSchema.safeParse(params.node)
  const name = params.name ?? ""
  if (!node.success) return <EmptyState data-testid="computer-missing">{noComputer(name)}</EmptyState>
  return <ComputerDetailPage key={`${node.data}/${name}`} node={node.data} name={name} />
}
