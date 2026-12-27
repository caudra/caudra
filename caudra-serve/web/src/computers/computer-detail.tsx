import { lazy, Suspense, useState } from "react"
import { Link, useNavigate, useParams } from "@tanstack/react-router"
import { ArrowLeftIcon, MonitorIcon, PanelTopIcon, ScalingIcon, SquareTerminalIcon, XIcon } from "lucide-react"

import { ADMIN_ACCESS, adminEditable, adminText, CHANGE } from "@/computers/admin"
import type { Computer, ComputerImage } from "@/computers/api"
import { networkDetail } from "@/computers/firewall"
import { NETWORK } from "@/computers/launches"
import { CHANGE_SIZE } from "@/computers/size"
import { SESSIONS } from "@/computers/sessions"
import { endsAt, keepsText, kindOf, sourceText } from "@/computers/templates"
import { creatorText, desktopText, imageText, isRunning, resourcesText } from "@/computers/text"
import { useComputerTerminals, useNodeComputers, useWatchTemplates } from "@/headless/use-computers"
import { useNodeFirewalls } from "@/headless/use-firewalls"
import { nodeIdSchema, type NodeId } from "@/lib/node"
import { machineLabel, nodeOffline, useApp } from "@/store"
import { NO_STATUS, terminalKey } from "@/store/terminals"
import { terminalName, type TerminalInfo } from "@/terminal/api"
import { When } from "#web/apps/manage/parts"
import { ActionCard } from "#web/components/surfaces/action-card"
import { DetailList, DetailRow } from "#web/components/surfaces/details"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "#web/components/ui/tabs"
import { formatTime } from "@/devices/text"
import { PageHeader } from "#web/fleet/layout"
import { INLINE_MARK } from "#web/hub-provider-accounts/manage-nodes"
import { MachineMark } from "#web/nodes/machine-mark"
import { ItemPlace } from "#web/spaces/page-scope"
import { usePageAddress } from "#web/spaces/space-pages"
import { useOpenComputerTerminal, useShowCenterTab } from "./address"
import { AdminDialog } from "./admin-dialog"
import { computerItem } from "./computer-card"
import { PendingCopyNotice } from "./copy-dialog"
import { KeptSessions, SessionsSection } from "./sessions-section"
import { FirewallButton, useFirewallOf } from "./firewall-sheet"
import { DraftNotice, KindPills, useTemplateOf } from "./lifecycle"
import { ComputerActions, ComputerLogs, ComputerStatePill, CreationProgress, FailedCreateCard, FailedRead, NextStartPill, OPEN_TERMINAL } from "./parts"
import { useTransferHold } from "./held"
import { ChangeSizeDialog } from "./size-dialog"

export const ALL_COMPUTERS = "Computers"
export const TERMINALS = "Terminals"
export const LOGS = "Logs"
export const DETAILS = "Details"
export const NO_TERMINALS = "No terminals open in this computer."
export const NOT_RUNNING = "Start the computer to open a terminal in it."
export const SHOW = "Show"
export const EXITED = "Exited"
export const LOADING_COMPUTER = "Loading the computer…"
export const DESKTOP = "Desktop"
export const DESKTOP_NOT_RUNNING = "Start the computer to see its desktop."
export const DESKTOP_STARTING = "The desktop is starting."
export const OFFLINE_DETAIL = "This machine is offline. The computer shows as last listed, and you can use it once the machine reconnects."
export const OFFLINE_UNLISTED_DETAIL = "This machine is offline. The computer shows here once the machine reconnects."
const LOADING_DESKTOP = "Loading the desktop…"

const DesktopView = lazy(() => import("./desktop-view").then((module) => ({ default: module.DesktopView })))

export function closeTerminalLabel(id: number): string {
  return `Close terminal ${id}`
}

/** Its CPUs, memory and disk, as "2 CPUs · 4 GiB · 16 GiB disk". */
function sizeSummary(computer: Computer): string {
  return `${resourcesText(computer)} · ${computer.disk_gib} GiB disk`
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
  const openTerminal = useOpenComputerTerminal()
  const held = useTransferHold(node, computer)
  const [opening, setOpening] = useState(false)
  const [failure, setFailure] = useState<string | null>(null)
  const open = async () => {
    setOpening(true)
    setFailure(await openTerminal(node, computer.name))
    setOpening(false)
  }
  if (terminals.length === 0) {
    if (!isRunning(computer) || held) return <EmptyState compact icon={SquareTerminalIcon}>{isRunning(computer) ? NO_TERMINALS : NOT_RUNNING}</EmptyState>
    return (
      <div className="flex flex-col gap-2">
        <ActionCard icon={SquareTerminalIcon} title={OPEN_TERMINAL} detail={NO_TERMINALS} disabled={opening} aria-busy={opening} onClick={() => void open()} data-testid="computer-terminals-empty" />
        {failure && <Notice tone="danger" role="alert" data-testid="computer-terminal-open-failed">{failure}</Notice>}
      </div>
    )
  }
  return <ul className="flex flex-col gap-2" data-testid="computer-terminals">{terminals.map((terminal) => <TerminalRow key={terminal.id} node={node} terminal={terminal} />)}</ul>
}

function DesktopSection({ node, computer }: { node: NodeId; computer: Computer }) {
  if (!isRunning(computer)) return <EmptyState compact icon={MonitorIcon}>{DESKTOP_NOT_RUNNING}</EmptyState>
  if (computer.desktop?.state === "starting") return <EmptyState compact icon={MonitorIcon}>{DESKTOP_STARTING}</EmptyState>
  if (computer.desktop?.state === "failed") return <Notice tone="danger" role="alert">{desktopText(computer)}</Notice>
  return (
    <div className="flex h-[70vh] min-h-64 flex-col overflow-hidden rounded-lg border">
      <Suspense fallback={<p role="status" className="p-3 text-sm text-muted-foreground">{LOADING_DESKTOP}</p>}>
        <DesktopView node={node} name={computer.name} place="detail" />
      </Suspense>
    </div>
  )
}

/** What `computer` was created with, offering `changeAdmin` when its administrator access may change. */
function DetailsSection({ node, computer, images, changeAdmin }: { node: NodeId; computer: Computer; images: ComputerImage[] | null; changeAdmin?: () => void }) {
  const { capabilities, lifecycle } = computer
  const source = sourceText(computer, useTemplateOf(node, computer))
  const keeps = keepsText(kindOf(computer))
  const admin = adminText(computer)
  const { summary, view } = useFirewallOf(node, computer)
  return (
    <DetailList testId="computer-details">
      {source && <DetailRow name="Template">{source}</DetailRow>}
      {keeps && <DetailRow name="After a stop">{keeps}</DetailRow>}
      {lifecycle?.deadline_ms != null && <DetailRow name="Ends">{endsAt(lifecycle.deadline_ms)}</DetailRow>}
      <DetailRow name="Image">{imageText(computer, images)}</DetailRow>
      <DetailRow name="Reference"><code className="break-all">{computer.image}</code></DetailRow>
      {computer.image_digest && <DetailRow name="Digest"><code className="break-all">{computer.image_digest}</code></DetailRow>}
      <DetailRow name="Resources">{sizeSummary(computer)}</DetailRow>
      {computer.home_gib != null && <DetailRow name="/home">{`${computer.home_gib} GiB`}</DetailRow>}
      <DetailRow name={NETWORK}>{networkDetail(summary, view?.status)}</DetailRow>
      <DetailRow name="Desktop">{desktopText(computer)}</DetailRow>
      {capabilities.user && <DetailRow name="User">{capabilities.user}</DetailRow>}
      {admin && (
        <DetailRow name={ADMIN_ACCESS}>
          <span className="flex flex-wrap items-center gap-x-2 gap-y-1" data-testid="computer-admin">
            {admin}
            {changeAdmin && adminEditable(computer) && (
              <Button size="xs" variant="outline" className="pointer-coarse:min-h-11" onClick={changeAdmin} data-testid="computer-change-admin">{CHANGE}</Button>
            )}
          </span>
        </DetailRow>
      )}
      {computer.project && <DetailRow name="Project">{computer.project}</DetailRow>}
      <DetailRow name="Created">{`${formatTime(computer.created_ms)} · ${creatorText(computer.created_by).toLowerCase()}`}</DetailRow>
      {computer.used_ms > 0 && <DetailRow name="Last used"><When at={computer.used_ms} /></DetailRow>}
      <DetailRow name="ID"><code className="break-all">{computer.id}</code></DetailRow>
    </DetailList>
  )
}

/** Whether sessions may run in `computer`. A template's draft never runs Caudra, and an older node tells no lifecycle. */
function hasSessions(computer: Computer): boolean {
  return computer.lifecycle != null && kindOf(computer) !== "draft"
}

/** The page's actions, none while a transfer holds the computer. */
function HeaderActions({ node, computer, removed }: { node: NodeId; computer: Computer; removed: () => void }) {
  const held = useTransferHold(node, computer)
  return <ComputerActions node={node} computer={computer} layout="header" removed={removed} locked={held?.detail} />
}

/** Computer `name` on `node`: its state and actions, its terminals, its desktop when it has one, the end of its logs, and
 * what it was created with. While `node` is offline, only what it was created with, as last listed. */
export function ComputerDetailPage({ node, name }: { node: NodeId; name: string }) {
  const offline = useApp((state) => nodeOffline(state, node))
  const { listing, error, images, runtime } = useNodeComputers(node, !offline)
  const refresh = useApp((state) => state.refreshComputers)
  const navigate = useNavigate()
  const back = usePageAddress("computers")
  const machine = useApp((state) => machineLabel(state, node))
  const computer = listing?.find((listed) => listed.name === name)
  const [sizing, setSizing] = useState(false)
  const [changingAdmin, setChangingAdmin] = useState(false)
  const failed = offline ? undefined : runtime?.failed.find((create) => create.name === name)
  useWatchTemplates(node, !offline && computer !== undefined && kindOf(computer) !== "independent")
  useNodeFirewalls(node, !offline && computer !== undefined)
  return (
    <>
      <Link to={back} className="flex items-center gap-1 self-start text-sm text-muted-foreground hover:text-foreground pointer-coarse:min-h-11" data-testid="all-computers">
        <ArrowLeftIcon aria-hidden className="size-4" />
        {ALL_COMPUTERS}
      </Link>
      {offline && <Notice tone="warning" data-testid="computer-offline">{listing === null ? OFFLINE_UNLISTED_DETAIL : OFFLINE_DETAIL}</Notice>}
      {error && !offline && <FailedRead refusal={error} retry={() => void refresh(node)} data-testid="computers-failed" />}
      {listing === null && !error && !offline && <p role="status" className="text-sm text-muted-foreground">{LOADING_COMPUTER}</p>}
      {listing && !computer && failed && <ul><FailedCreateCard node={node} failed={failed} images={images} /></ul>}
      {listing && !computer && !failed && <EmptyState data-testid="computer-missing">{noComputer(name)}</EmptyState>}
      {computer && offline && (
        <>
          <PageHeader title={computer.name} topic="computers" description={`${imageText(computer, images)} · ${resourcesText(computer)}`} />
          <DetailsSection node={node} computer={computer} images={images} />
          <KeptSessions node={node} computer={computer} />
        </>
      )}
      {computer && !offline && (
        <>
          <PageHeader
            title={computer.name}
            topic="computers"
            description={`${imageText(computer, images)} · ${resourcesText(computer)}`}
            actions={<HeaderActions node={node} computer={computer} removed={() => void navigate({ to: back })} />}
          />
          <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted-foreground" data-testid="computer-meta">
            <ComputerStatePill computer={computer} />
            <ItemPlace kind="computer" id={computerItem(node, computer.name)} />
            <NextStartPill computer={computer} />
            <KindPills node={node} computer={computer} />
            {computer.state !== "creating" && <FirewallButton node={node} computer={computer} reachable />}
            {machine && <span><MachineMark node={node} className={INLINE_MARK} />{machine}</span>}
            <span>{creatorText(computer.created_by)}</span>
            {computer.used_ms > 0 && <span>Used <When at={computer.used_ms} /></span>}
            <span className="flex items-center gap-1" data-testid="computer-size">
              {sizeSummary(computer)}
              {computer.state !== "creating" && (
                <Button size="xs" variant="ghost" className="pointer-coarse:min-h-11" onClick={() => setSizing(true)} data-testid="computer-change-size">
                  <ScalingIcon aria-hidden />
                  {CHANGE_SIZE}
                </Button>
              )}
            </span>
          </div>
          <DraftNotice node={node} computer={computer} />
          <PendingCopyNotice node={node} computer={computer} />
          {sizing && <ChangeSizeDialog node={node} name={computer.name} close={() => setSizing(false)} />}
          {changingAdmin && <AdminDialog node={node} computer={computer} close={() => setChangingAdmin(false)} />}
          <CreationProgress computer={computer} image={imageText(computer, images)} className="rounded-xl border bg-card p-4" />
          {computer.state === "creating" ? (
            <DetailsSection node={node} computer={computer} images={images} />
          ) : (
          <Tabs defaultValue="terminals">
            <TabsList className="max-w-full justify-start overflow-x-auto pointer-coarse:h-11">
              <TabsTrigger value="terminals">{TERMINALS}</TabsTrigger>
              {computer.capabilities.desktop && <TabsTrigger value="desktop">{DESKTOP}</TabsTrigger>}
              {hasSessions(computer) && <TabsTrigger value="sessions">{SESSIONS}</TabsTrigger>}
              <TabsTrigger value="logs">{LOGS}</TabsTrigger>
              <TabsTrigger value="details">{DETAILS}</TabsTrigger>
            </TabsList>
            <TabsContent value="terminals" className="pt-2"><TerminalsSection node={node} computer={computer} /></TabsContent>
            {computer.capabilities.desktop && <TabsContent value="desktop" className="pt-2"><DesktopSection node={node} computer={computer} /></TabsContent>}
            {hasSessions(computer) && <TabsContent value="sessions" className="pt-2"><SessionsSection node={node} computer={computer} /></TabsContent>}
            <TabsContent value="logs" className="pt-2"><ComputerLogs node={node} name={computer.name} /></TabsContent>
            <TabsContent value="details" className="pt-2"><DetailsSection node={node} computer={computer} images={images} changeAdmin={() => setChangingAdmin(true)} /></TabsContent>
          </Tabs>
          )}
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
