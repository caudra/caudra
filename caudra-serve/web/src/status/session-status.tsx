import { CircleAlertIcon, CircleIcon, CloudOffIcon, LoaderCircleIcon, MonitorIcon, TerminalIcon } from "lucide-react"
import type { ReactNode } from "react"

import { SidebarMenuSub, SidebarMenuSubItem } from "@/components/ui/sidebar"
import type { NodeId } from "@/lib/node"
import { OFFLINE } from "@/nodes/nodes-panel"
import type { PaneState, SessionStatus as Status } from "@/status/stream"
import { nodeLabel, useApp, type AppState } from "@/store"
import { TaskLink } from "@/orchestration/task-link"

export const IN_A_TERMINAL = "In a terminal"
export const IN_TERMINAL = "in terminal"
export const WORKING = "Working"
export const IDLE = "Idle"
export const FAILED = "Failed"
export const BLOCKED = "Blocked"
export const STOPPING = "Stopping"
const BLOCKED_ON = {
  permission: "Blocked: permission",
  question: "Blocked: question",
  auth: "Blocked: sign-in",
} as const

export function moreSubagents(count: number): string {
  return `+${count} more`
}

/** What a session does, in a word or two. An outcome nobody looked at yet
 * reads as idle, or as failed. */
export function stateLabel(state: PaneState): string {
  if (typeof state === "object") {
    return state.blocked === null ? BLOCKED : BLOCKED_ON[state.blocked]
  }
  switch (state) {
    case "working":
      return WORKING
    case "error":
      return FAILED
    case "idle":
    case "done":
      return IDLE
  }
}

function StateIcon({ state }: { state: PaneState }) {
  if (state === "working") {
    return <LoaderCircleIcon aria-hidden className="size-3 animate-spin" data-testid="status-spinner" />
  }
  if (typeof state === "object" || state === "error") {
    return <CircleAlertIcon aria-hidden className="size-3 text-amber-600 dark:text-amber-400" />
  }
  return <CircleIcon aria-hidden className="size-2" />
}

function statusOf(statuses: Record<string, Status>, id: string): Status | undefined {
  return Object.hasOwn(statuses, id) ? statuses[id] : undefined
}

/** Whether the last list of held sessions says another process holds `id`.
 * A live status stream knows better, as that list is only as fresh as the
 * last refresh. */
function heldWhileNotLive(state: AppState, id: string): boolean {
  return !state.statusLive && Object.hasOwn(state.held, id)
}

/** Whether a row has a status line: its session is open somewhere. */
export function useHasStatus(id: string): boolean {
  return useApp((state) => Object.hasOwn(state.statuses, id) || heldWhileNotLive(state, id))
}

function HolderNode({ node }: { node: NodeId }) {
  const label = useApp((state) => nodeLabel(state, node))
  return (
    <>
      <span aria-hidden>·</span>
      <MonitorIcon aria-hidden className="size-3" />
      <span className="truncate" data-testid="status-node">
        {label}
      </span>
    </>
  )
}

/** What the session does and who holds it open, as one line of a sidebar
 * row. A session open in a terminal that does not say what it does, as on
 * Windows, shows only where it is open. A linked node's session whose
 * holder went offline may still run there, so it says only that. */
export function SessionStatus({ id }: { id: string }) {
  const status = useApp((state) => statusOf(state.statuses, id))
  const held = useApp((state) => heldWhileNotLive(state, id))
  const holderNode = status?.held_by && <HolderNode node={status.held_by.node} />
  if (status?.offline) {
    return (
      <StatusLine testId="session-status" holder={status.holder} offline>
        <CloudOffIcon aria-hidden className="size-3" />
        <span data-testid="status-label">{OFFLINE}</span>
        {holderNode}
      </StatusLine>
    )
  }
  if (status === undefined || status.state === null) {
    return status !== undefined || held ? (
      <StatusLine testId="session-status" holder="terminal">
        <TerminalIcon aria-hidden className="size-3" />
        <span>{IN_A_TERMINAL}</span>
        {holderNode}
      </StatusLine>
    ) : null
  }
  const terminal = status.holder === "terminal"
  const stopping = status.stopping === true
  return (
    <StatusLine testId="session-status" holder={status.holder}>
      {stopping ? <CircleIcon aria-hidden className="size-2" /> : <StateIcon state={status.state} />}
      <span data-testid="status-label">{stopping ? STOPPING : stateLabel(status.state)}</span>
      {terminal && (
        <>
          <span aria-hidden>·</span>
          <TerminalIcon aria-hidden className="size-3" />
          <span>{IN_TERMINAL}</span>
        </>
      )}
      {holderNode}
    </StatusLine>
  )
}

function StatusLine({
  testId,
  holder,
  offline = false,
  children,
}: {
  testId: string
  holder: Status["holder"]
  offline?: boolean
  children: ReactNode
}) {
  return (
    <span
      className="flex items-center gap-1 truncate text-xs text-muted-foreground"
      data-testid={testId}
      data-holder={holder ?? undefined}
      data-offline={offline || undefined}
    >
      {children}
    </span>
  )
}

/** The subagents the session still runs, oldest first, and how many more
 * it runs than it lists. */
export function SessionSubagents({ id }: { id: string }) {
  const status = useApp((state) => statusOf(state.statuses, id))
  if (status === undefined || (status.subagents.length === 0 && status.more === 0)) {
    return null
  }
  return (
    <SidebarMenuSub data-testid="subagents">
      {status.subagents.map((subagent) => (
        <SidebarMenuSubItem
          key={subagent.id}
          className="flex items-center gap-1.5 px-2 py-0.5 text-xs text-muted-foreground"
          data-testid="subagent"
        >
          <LoaderCircleIcon aria-hidden className="size-3 shrink-0 animate-spin" />
          <TaskLink sessionId={id} taskId={subagent.id}>
            <span className="truncate">{subagent.name}</span>
          </TaskLink>
        </SidebarMenuSubItem>
      ))}
      {status.more > 0 && (
        <SidebarMenuSubItem className="px-2 py-0.5 text-xs text-muted-foreground" data-testid="more-subagents">
          {moreSubagents(status.more)}
        </SidebarMenuSubItem>
      )}
    </SidebarMenuSub>
  )
}
