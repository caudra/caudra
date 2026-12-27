import { CloudOffIcon, LoaderCircleIcon, MonitorIcon, OctagonXIcon, PauseIcon } from "lucide-react"
import type { ReactNode } from "react"
import { useShallow } from "zustand/react/shallow"

import { Badge } from "#web/components/ui/badge"
import { MachineMark } from "#web/nodes/machine-mark"
import type { NodeId } from "@/lib/node"
import { machineOf, OFFLINE, ONLINE, PAUSED, REVOKED, useApp, type Machine, type Reach } from "@/store"

export const REACH_TEXT: Record<Reach, string> = {
  revoked: REVOKED,
  online: ONLINE,
  reconnecting: "Reconnecting",
  offline: OFFLINE,
  blocked: "Spaces not applied",
  paused: PAUSED,
  refused: "Revoked or denied",
  removed: "Removed",
  version: "Version mismatch",
}

export const REACH_ICONS: Record<Reach, ReactNode> = {
  revoked: <OctagonXIcon aria-hidden />,
  online: <MonitorIcon aria-hidden />,
  reconnecting: <LoaderCircleIcon aria-hidden className="animate-spin" />,
  offline: <CloudOffIcon aria-hidden />,
  blocked: <OctagonXIcon aria-hidden />,
  paused: <PauseIcon aria-hidden />,
  refused: <OctagonXIcon aria-hidden />,
  removed: <OctagonXIcon aria-hidden />,
  version: <OctagonXIcon aria-hidden />,
}

export function machineIcon(machine: Machine): ReactNode {
  return (
    <>
      <MachineMark node={machine.node} />
      {machine.reach !== "online" && REACH_ICONS[machine.reach]}
    </>
  )
}

/** `machine`'s name, and how it reaches the page unless it is online. */
export function machineLine(machine: Machine): string {
  return machine.reach === "online" ? machine.label : `${machine.label} · ${REACH_TEXT[machine.reach]}`
}

/** The machine a session works on and how it reaches the page; nothing for
 * the server's own while no other machine is paired. */
export function MachineChip({ node, sessionId, className }: { node: NodeId; sessionId: string; className?: string }) {
  const machine = useApp(useShallow((state) => machineOf(state, node, sessionId)))
  if (machine === null) return null
  return (
    <Badge
      variant={machine.reach === "online" ? "secondary" : "outline"}
      className={className}
      title={REACH_TEXT[machine.reach]}
      data-testid="node-chip"
      data-reach={machine.reach}
    >
      {machineIcon(machine)}
      <span className="max-w-40 truncate">{machine.label}</span>
      {machine.reach !== "online" && <span>· {REACH_TEXT[machine.reach]}</span>}
    </Badge>
  )
}

/** Names the machine a panel shows, the server's own only once another
 * machine is paired. */
export function MachineName({ node }: { node: NodeId }) {
  const machine = useApp(useShallow((state) => machineOf(state, node)))
  if (machine === null) return null
  return (
    <span
      className="flex min-w-0 shrink-0 items-center gap-1 px-1 text-xs text-muted-foreground"
      data-testid="panel-machine"
      data-reach={machine.reach}
      title={machine.label}
    >
      <MachineMark node={machine.node} className="size-3" />
      <span className="max-w-40 truncate @max-[19rem]/workbench:sr-only @min-[19rem]/workbench:max-w-[30cqi] @max-[31rem]/workbench:pointer-coarse:sr-only">On {machine.label}</span>
    </span>
  )
}
