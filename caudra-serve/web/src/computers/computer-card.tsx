import { useState, type DragEvent } from "react"
import { useNavigate } from "@tanstack/react-router"
import { ArrowRightLeftIcon, LoaderCircleIcon, MonitorIcon } from "lucide-react"

import type { Computer, ComputerImage } from "@/computers/api"
import { COPYING } from "@/computers/launches"
import { isUpdating, UPDATING } from "@/computers/updates"
import { keepsText, kindOf, sourceText } from "@/computers/templates"
import { creatorText, imageText, resourcesText } from "@/computers/text"
import type { NodeId } from "@/lib/node"
import { nodeUpdate, useApp } from "@/store"
import { When } from "#web/apps/manage/parts"
import { ListCard } from "#web/components/surfaces/list-card"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { ItemPlace, useHeld, useItemMenu } from "#web/spaces/page-scope"
import { AdminDialog } from "./admin-dialog"
import { SelectBox } from "./computer-selection"
import { PendingCopyNotice } from "./copy-dialog"
import { FirewallButton } from "./firewall-sheet"
import { KindPills, useTemplateOf } from "./lifecycle"
import { ComputerActions, ComputerStatePill, CreationProgress, NextStartPill } from "./parts"
import { ChangeSizeDialog } from "./size-dialog"
import { useTransferHold } from "./held"

export const DESKTOP = "Desktop"
export const OFFLINE = "Offline"
export const OFFLINE_LISTED = "This machine is offline. Its computers show as last listed, and you can use them once it reconnects."
export const OFFLINE_UNLISTED = "This machine is offline. Its computers show here once it reconnects."

/** The ID a computer has among the things of the spaces. */
export const computerItem = (node: NodeId, name: string) => `${node}/${name}`

function usedText(computer: Computer) {
  return computer.used_ms > 0 ? <span>Used <When at={computer.used_ms} /></span> : null
}

/** Whether a row is chosen for the actions on many computers, and how to choose it: alone, or with `extend` the rows from
 * the last one picked. */
export interface RowSelection {
  chosen: boolean
  pick: (extend: boolean) => void
}

/** Starting and ending a drag of the row onto another machine's heading. */
export interface RowDrag {
  start: (event: DragEvent<HTMLElement>) => void
  end: () => void
}

/** A computer's row, which opens it and offers its actions only while its machine is `reachable`. With `selection`, a box
 * chooses it, and with `drag` it can be dropped on another machine's heading. While a transfer holds it, it says so and
 * offers no action. */
export function ComputerCard({ node, computer, images, reachable, selection, drag }: { node: NodeId; computer: Computer; images: ComputerImage[] | null; reachable: boolean; selection?: RowSelection; drag?: RowDrag }) {
  const navigate = useNavigate()
  const [sizing, setSizing] = useState(false)
  const [admin, setAdmin] = useState(false)
  const template = useTemplateOf(node, computer)
  const source = sourceText(computer, template)
  const keeps = keepsText(kindOf(computer))
  const copying = useApp((state) => (state.copyingComputers[node] ?? []).includes(computer.id))
  const updating = useApp((state) => isUpdating(nodeUpdate(state, node)?.job, computer.id))
  const held = useTransferHold(node, computer)
  const item = computerItem(node, computer.name)
  const { sharedIn } = useHeld()
  const inSpaces = useItemMenu()
  const stuck = held?.mark.kind === "outgoing" && held.mark.mode === null
  return (
    <ListCard
      icon={MonitorIcon}
      title={computer.name}
      onOpen={reachable ? () => void navigate({ to: "/hub/computers/$node/$name", params: { node, name: computer.name } }) : undefined}
      wholeCard
      leading={selection && <SelectBox name={computer.name} chosen={selection.chosen} pick={selection.pick} />}
      pills={
        <>
          <ComputerStatePill computer={computer} />
          <ItemPlace kind="computer" id={item} />
          {computer.capabilities.desktop && <StatusPill size="sm" label={DESKTOP} />}
          <NextStartPill computer={computer} />
          <KindPills node={node} computer={computer} />
          {computer.state !== "creating" && <FirewallButton node={node} computer={computer} reachable={reachable} />}
          {copying && <StatusPill size="sm" tone="busy" icon={LoaderCircleIcon} spin label={COPYING} data-testid="computer-copying" />}
          {updating && <StatusPill size="sm" tone="busy" icon={LoaderCircleIcon} spin label={UPDATING} data-testid="computer-updating" />}
          {held && <StatusPill size="sm" tone={stuck ? "warn" : "busy"} icon={stuck ? ArrowRightLeftIcon : LoaderCircleIcon} spin={!stuck} label={held.label} data-testid="computer-transfer" data-kind={held.mark.kind} />}
          {reachable && <ComputerActions node={node} computer={computer} layout="row" changeSize={() => setSizing(true)} changeAdmin={() => setAdmin(true)} inSpaces={inSpaces.actions("computer", item)} sharedIn={sharedIn("computer", item)} locked={held?.detail} />}
        </>
      }
      meta={
        <span className="flex flex-wrap gap-x-3 gap-y-0.5" data-testid="computer-meta">
          <span className="break-all">{source ?? imageText(computer, images)}</span>
          {keeps && <span>{keeps}</span>}
          <span>{resourcesText(computer)}</span>
          {computer.project && <span className="break-all">{computer.project}</span>}
          <span>{creatorText(computer.created_by)}</span>
          {usedText(computer)}
        </span>
      }
      data-testid="computer-row"
      data-computer={computer.name}
      draggable={drag !== undefined}
      onDragStart={drag?.start}
      onDragEnd={drag?.end}
    >
      {inSpaces.dialogs}
      {reachable && <CreationProgress computer={computer} image={imageText(computer, images)} className="mt-2" />}
      {reachable && <PendingCopyNotice node={node} computer={computer} className="mt-2" />}
      {sizing && <ChangeSizeDialog node={node} name={computer.name} close={() => setSizing(false)} />}
      {admin && <AdminDialog node={node} computer={computer} close={() => setAdmin(false)} />}
    </ListCard>
  )
}
