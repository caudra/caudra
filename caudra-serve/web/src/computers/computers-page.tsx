import { useNavigate, useRouter, useRouterState } from "@tanstack/react-router"
import { MonitorIcon, PlusIcon } from "lucide-react"

import { UNAVAILABLE, type Computer, type ComputerImage } from "@/computers/api"
import { COMPUTERS_TITLE, creatorText, imageText, resourcesText } from "@/computers/text"
import { docsAddress } from "@/docs/address"
import { useNodeComputers } from "@/headless/use-computers"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { machineLabel, useApp } from "@/store"
import { When } from "#web/apps/manage/parts"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard } from "#web/components/surfaces/list-card"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { useDocsNavigation } from "#web/docs/navigation"
import topics from "#web/docs/topics.json"
import { PageHeader } from "#web/fleet/layout"
import { INLINE_MARK } from "#web/hub-provider-accounts/manage-nodes"
import { MachineMark } from "#web/nodes/machine-mark"
import { computersSearch, COMPUTERS_PATH } from "./address"
import { CreateComputerDialog, NEW_COMPUTER } from "./create-dialog"
import { ComputerActions, ComputerStatePill, FailedRead, RuntimeCard } from "./parts"

export const COMPUTERS_DETAIL = "Virtual machines on this server. Each has its own disk and terminals, and you and your agents share them."
export const NO_COMPUTERS = "No computers yet. Create one to get a Linux machine separate from this server."
export const NO_SERVICE = "This server does not run computers."
export const LOADING_COMPUTERS = "Loading computers…"
export const DESKTOP = "Desktop"
export const HOW_COMPUTERS_WORK = "How computers work"

function usedText(computer: Computer) {
  return <span>Used <When at={computer.used_ms} /></span>
}

function HowComputersWork() {
  const { open } = useDocsNavigation()
  return (
    <Button variant="link" size="sm" className="pointer-coarse:min-h-11" onClick={() => open(docsAddress(topics.computers) ?? undefined)}>
      {HOW_COMPUTERS_WORK}
    </Button>
  )
}

function ComputerCard({ node, computer, images }: { node: NodeId; computer: Computer; images: ComputerImage[] | null }) {
  const navigate = useNavigate()
  const machine = useApp((state) => machineLabel(state, node))
  return (
    <ListCard
      icon={MonitorIcon}
      title={computer.name}
      onOpen={() => void navigate({ to: "/hub/computers/$node/$name", params: { node, name: computer.name } })}
      wholeCard
      pills={
        <>
          <ComputerStatePill computer={computer} />
          {computer.capabilities.desktop && <StatusPill size="sm" label={DESKTOP} />}
          <ComputerActions node={node} computer={computer} layout="row" />
        </>
      }
      meta={
        <span className="flex flex-wrap gap-x-3 gap-y-0.5" data-testid="computer-meta">
          {machine && <span><MachineMark node={node} className={INLINE_MARK} />{machine}</span>}
          <span className="break-all">{imageText(computer, images)}</span>
          <span>{resourcesText(computer)}</span>
          {computer.project && <span className="break-all">{computer.project}</span>}
          <span>{creatorText(computer.created_by)}</span>
          {usedText(computer)}
        </span>
      }
      data-testid="computer-row"
      data-computer={computer.name}
    />
  )
}

/** The computers of the server's own node, the kernel's consent card while it is missing, and the New computer dialog,
 * which the address opens. */
export function ComputersPage() {
  const node = SELF_NODE
  const { listing, error, runtime, runtimeError, images } = useNodeComputers(node)
  const refresh = useApp((state) => state.refreshComputers)
  const router = useRouter()
  const creating = useRouterState({ select: (state) => computersSearch(state.location.search).create === true })
  const showCreate = (open: boolean) => void router.navigate({ to: COMPUTERS_PATH, search: open ? { create: true } : {}, replace: true })
  const retry = () => void refresh(node)
  const unavailable = error?.reason === UNAVAILABLE
  const installed = runtime?.installed ?? false
  return (
    <>
      <PageHeader
        title={COMPUTERS_TITLE}
        topic="computers"
        description={COMPUTERS_DETAIL}
        actions={
          !unavailable && (
            <Button size="sm" className="pointer-coarse:min-h-11" disabled={!installed} onClick={() => showCreate(true)} data-testid="computer-new">
              <PlusIcon aria-hidden />
              {NEW_COMPUTER}
            </Button>
          )
        }
      />
      {unavailable ? (
        <EmptyState icon={MonitorIcon} data-testid="computers-unavailable">{NO_SERVICE}</EmptyState>
      ) : (
        <>
          {error && <FailedRead refusal={error} retry={retry} data-testid="computers-failed" />}
          {runtimeError && <FailedRead refusal={runtimeError} retry={retry} data-testid="computers-runtime-failed" />}
          {runtime && <RuntimeCard node={node} runtime={runtime} />}
          {listing === null && !error && <p role="status" className="text-sm text-muted-foreground">{LOADING_COMPUTERS}</p>}
          {listing?.length === 0 && installed && <EmptyState icon={MonitorIcon} action={<HowComputersWork />} data-testid="computers-empty">{NO_COMPUTERS}</EmptyState>}
          {listing && listing.length > 0 && (
            <ul className="flex flex-col gap-2" data-testid="computers">
              {listing.map((computer) => <ComputerCard key={computer.name} node={node} computer={computer} images={images} />)}
            </ul>
          )}
        </>
      )}
      {creating && installed && <CreateComputerDialog node={node} close={() => showCreate(false)} />}
    </>
  )
}
