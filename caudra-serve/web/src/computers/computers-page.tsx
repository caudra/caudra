import { useState } from "react"
import { useNavigate, useRouter, useRouterState } from "@tanstack/react-router"
import { MonitorIcon, PlusIcon } from "lucide-react"
import { useShallow } from "zustand/react/shallow"

import { UNAVAILABLE, type Computer, type ComputerImage, type FailedCreate } from "@/computers/api"
import { COMPUTERS_TITLE, creatorText, imageText, resourcesText } from "@/computers/text"
import { docsAddress } from "@/docs/address"
import { useNodeComputers } from "@/headless/use-computers"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { machineLabel, nodeComputers, nodeOffline, remoteMachines, useApp, type AppState } from "@/store"
import { When } from "#web/apps/manage/parts"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { useDocsNavigation } from "#web/docs/navigation"
import topics from "#web/docs/topics.json"
import { PageHeader } from "#web/fleet/layout"
import { MachineMark } from "#web/nodes/machine-mark"
import { computersSearch, COMPUTERS_PATH } from "./address"
import { CreateComputerDialog, NEW_COMPUTER } from "./create-dialog"
import { ComputerActions, ComputerStatePill, CreationProgress, FailedCreateCard, FailedRead, NextStartPill, RuntimeCard } from "./parts"
import { ChangeSizeDialog } from "./size-dialog"

export const COMPUTERS_DETAIL = "Virtual machines on this server and the machines linked to it. Each has its own disk and terminals, and you and your agents share them."
export const NO_COMPUTERS = "No computers yet. Create one to get a Linux machine separate from this server."
export const NO_SERVICE = "This server does not run computers."
export const NO_MACHINE_SERVICE = "This machine does not run computers."
export const LOADING_COMPUTERS = "Loading computers…"
export const DESKTOP = "Desktop"
export const HOW_COMPUTERS_WORK = "How computers work"
export const OFFLINE = "Offline"
export const OFFLINE_LISTED = "This machine is offline. Its computers show as last listed, and you can use them once it reconnects."
export const OFFLINE_UNLISTED = "This machine is offline. Its computers show here once it reconnects."

function usedText(computer: Computer) {
  return computer.used_ms > 0 ? <span>Used <When at={computer.used_ms} /></span> : null
}

function HowComputersWork() {
  const { open } = useDocsNavigation()
  return (
    <Button variant="link" size="sm" className="pointer-coarse:min-h-11" onClick={() => open(docsAddress(topics.computers) ?? undefined)}>
      {HOW_COMPUTERS_WORK}
    </Button>
  )
}

/** A computer's row, which opens it and offers its actions only while its machine is `reachable`. */
function ComputerCard({ node, computer, images, reachable }: { node: NodeId; computer: Computer; images: ComputerImage[] | null; reachable: boolean }) {
  const navigate = useNavigate()
  const [sizing, setSizing] = useState(false)
  return (
    <ListCard
      icon={MonitorIcon}
      title={computer.name}
      onOpen={reachable ? () => void navigate({ to: "/hub/computers/$node/$name", params: { node, name: computer.name } }) : undefined}
      wholeCard
      pills={
        <>
          <ComputerStatePill computer={computer} />
          {computer.capabilities.desktop && <StatusPill size="sm" label={DESKTOP} />}
          <NextStartPill computer={computer} />
          {reachable && <ComputerActions node={node} computer={computer} layout="row" changeSize={() => setSizing(true)} />}
        </>
      }
      meta={
        <span className="flex flex-wrap gap-x-3 gap-y-0.5" data-testid="computer-meta">
          <span className="break-all">{imageText(computer, images)}</span>
          <span>{resourcesText(computer)}</span>
          {computer.project && <span className="break-all">{computer.project}</span>}
          <span>{creatorText(computer.created_by)}</span>
          {usedText(computer)}
        </span>
      }
      data-testid="computer-row"
      data-computer={computer.name}
    >
      {reachable && <CreationProgress computer={computer} image={imageText(computer, images)} className="mt-2" />}
      {sizing && <ChangeSizeDialog node={node} name={computer.name} close={() => setSizing(false)} />}
    </ListCard>
  )
}

function ComputerList({ node, listing, failed = [], images, reachable }: { node: NodeId; listing: Computer[]; failed?: FailedCreate[]; images: ComputerImage[] | null; reachable: boolean }) {
  return (
    <ul className="flex flex-col gap-2" data-testid="computers">
      {listing.map((computer) => <ComputerCard key={computer.name} node={node} computer={computer} images={images} reachable={reachable} />)}
      {failed.map((create) => <FailedCreateCard key={create.name} node={node} failed={create} images={images} />)}
    </ul>
  )
}

/** `node`'s computers, read while it is linked, and as last listed, offering nothing, while it is `offline`. */
function MachineComputers({ node, offline, unavailable }: { node: NodeId; offline: boolean; unavailable: string }) {
  const { listing, error, runtime, runtimeError, images } = useNodeComputers(node, !offline)
  const refresh = useApp((state) => state.refreshComputers)
  const retry = () => void refresh(node)
  const installed = runtime?.installed ?? false
  const failed = runtime?.failed ?? []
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
      {listing?.length === 0 && failed.length === 0 && installed && <EmptyState icon={MonitorIcon} action={<HowComputersWork />} data-testid="computers-empty">{NO_COMPUTERS}</EmptyState>}
      {listing && listing.length + failed.length > 0 && <ComputerList node={node} listing={listing} failed={failed} images={images} reachable />}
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

/** The computers of the server's own node and of each machine linked to it, grouped by machine once any is linked, the
 * kernel's consent card while a machine's is missing, and the New computer dialog, which the address opens. */
export function ComputersPage() {
  const machines = useApp(useShallow(machinesOf))
  const creatableNow = useApp(useShallow(creatable))
  const serverRuns = useApp((state) => nodeComputers(state, SELF_NODE).error?.reason !== UNAVAILABLE)
  const router = useRouter()
  const creating = useRouterState({ select: (state) => computersSearch(state.location.search).create === true })
  const showCreate = (open: boolean) => void router.navigate({ to: COMPUTERS_PATH, search: open ? { create: true } : {}, replace: true })
  const grouped = machines.length > 1
  return (
    <>
      <PageHeader
        title={COMPUTERS_TITLE}
        topic="computers"
        description={COMPUTERS_DETAIL}
        actions={
          (grouped || serverRuns) && (
            <Button size="sm" className="pointer-coarse:min-h-11" disabled={creatableNow.length === 0} onClick={() => showCreate(true)} data-testid="computer-new">
              <PlusIcon aria-hidden />
              {NEW_COMPUTER}
            </Button>
          )
        }
      />
      {grouped ? (
        <div className="flex flex-col gap-6">{machines.map((node) => <MachineSection key={node} node={node} />)}</div>
      ) : (
        <MachineComputers node={SELF_NODE} offline={false} unavailable={NO_SERVICE} />
      )}
      {creating && creatableNow.length > 0 && <CreateComputerDialog machines={creatableNow} close={() => showCreate(false)} />}
    </>
  )
}
