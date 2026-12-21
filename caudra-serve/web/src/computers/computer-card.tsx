import { useState } from "react"
import { useNavigate } from "@tanstack/react-router"
import { LoaderCircleIcon, MonitorIcon } from "lucide-react"

import type { Computer, ComputerImage } from "@/computers/api"
import { COPYING } from "@/computers/launches"
import { keepsText, kindOf, sourceText } from "@/computers/templates"
import { creatorText, imageText, resourcesText } from "@/computers/text"
import type { NodeId } from "@/lib/node"
import { useApp } from "@/store"
import { When } from "#web/apps/manage/parts"
import { ListCard } from "#web/components/surfaces/list-card"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { AdminDialog } from "./admin-dialog"
import { PendingCopyNotice } from "./copy-dialog"
import { FirewallButton } from "./firewall-sheet"
import { KindPills, useTemplateOf } from "./lifecycle"
import { ComputerActions, ComputerStatePill, CreationProgress, NextStartPill } from "./parts"
import { ChangeSizeDialog } from "./size-dialog"

export const DESKTOP = "Desktop"
export const OFFLINE = "Offline"
export const OFFLINE_LISTED = "This machine is offline. Its computers show as last listed, and you can use them once it reconnects."
export const OFFLINE_UNLISTED = "This machine is offline. Its computers show here once it reconnects."

function usedText(computer: Computer) {
  return computer.used_ms > 0 ? <span>Used <When at={computer.used_ms} /></span> : null
}

/** A computer's row, which opens it and offers its actions only while its machine is `reachable`. */
export function ComputerCard({ node, computer, images, reachable }: { node: NodeId; computer: Computer; images: ComputerImage[] | null; reachable: boolean }) {
  const navigate = useNavigate()
  const [sizing, setSizing] = useState(false)
  const [admin, setAdmin] = useState(false)
  const template = useTemplateOf(node, computer)
  const source = sourceText(computer, template)
  const keeps = keepsText(kindOf(computer))
  const copying = useApp((state) => (state.copyingComputers[node] ?? []).includes(computer.id))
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
          <KindPills node={node} computer={computer} />
          {computer.state !== "creating" && <FirewallButton node={node} computer={computer} reachable={reachable} />}
          {copying && <StatusPill size="sm" tone="busy" icon={LoaderCircleIcon} spin label={COPYING} data-testid="computer-copying" />}
          {reachable && <ComputerActions node={node} computer={computer} layout="row" changeSize={() => setSizing(true)} changeAdmin={() => setAdmin(true)} />}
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
    >
      {reachable && <CreationProgress computer={computer} image={imageText(computer, images)} className="mt-2" />}
      {reachable && <PendingCopyNotice node={node} computer={computer} className="mt-2" />}
      {sizing && <ChangeSizeDialog node={node} name={computer.name} close={() => setSizing(false)} />}
      {admin && <AdminDialog node={node} computer={computer} close={() => setAdmin(false)} />}
    </ListCard>
  )
}
