import { CloudOffIcon, LoaderCircleIcon, MonitorIcon, SquareTerminalIcon, TerminalIcon } from "lucide-react"

import { SidebarMenuSub, SidebarMenuSubItem } from "@/components/ui/sidebar"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { SessionStatus as Status } from "@/events/stream"
import { nodeLabel, OFFLINE, useApp, type AppState } from "@/store"
import { TaskLink } from "@/orchestration/task-link"

export const IN_TERMINAL = "in terminal"
export const STOPPING = "Stopping"

export function moreSubagents(count: number): string {
  return `+${count} more`
}

export function subagentsLabel(count: number): string {
  return count === 1 ? "1 subagent" : `${count} subagents`
}

export function shellsLabel(count: number): string {
  return count === 1 ? "1 shell running" : `${count} shells running`
}

function statusOf(statuses: Record<string, Status>, id: string): Status | undefined {
  return Object.hasOwn(statuses, id) ? statuses[id] : undefined
}

/** Whether the last list of held sessions says another process holds `id`.
 * A live event stream knows better, as that list is only as fresh as the
 * last refresh. */
function heldWhileNotLive(state: AppState, id: string): boolean {
  return !state.statusLive && Object.hasOwn(state.held, id)
}

/** Whether a terminal has `id` open, which keeps it from this page's close or delete. */
export function heldInTerminal(state: AppState, id: string): boolean {
  const status = statusOf(state.statuses, id)
  return status === undefined ? heldWhileNotLive(state, id) : status.state === null || status.holder === "terminal"
}

function Machine({ node }: { node: NodeId }) {
  const label = useApp((state) => nodeLabel(state, node))
  return (
    <span className="flex min-w-0 items-center gap-1">
      <MonitorIcon aria-hidden className="size-3 shrink-0" />
      <span className="truncate" data-testid="status-node">
        {label}
      </span>
    </span>
  )
}

/** Where a session is, when that is more than this server: the machine
 * that lists or holds it, and a terminal that has it open. A linked node's
 * session whose holder went offline may still run there, so it says only
 * that. */
export function SessionHolder({ id, node }: { id: string; node: NodeId }) {
  const status = useSessionStatus(id)
  const held = useApp((state) => heldWhileNotLive(state, id))
  const terminal = useApp((state) => heldInTerminal(state, id))
  const machine = status?.held_by?.node ?? (node === SELF_NODE ? null : node)
  const offline = status?.offline === true
  if (!offline && !terminal && machine === null) {
    return null
  }
  return (
    <span
      className="flex min-w-0 shrink items-center gap-1.5 overflow-hidden"
      data-testid="session-status"
      data-holder={status?.holder ?? (held ? "terminal" : undefined)}
      data-offline={offline || undefined}
    >
      {offline ? (
        <span className="flex min-w-0 items-center gap-1">
          <CloudOffIcon aria-hidden className="size-3 shrink-0" />
          <span className="truncate">{OFFLINE}</span>
        </span>
      ) : (
        terminal && (
          <span className="flex min-w-0 items-center gap-1">
            <TerminalIcon aria-hidden className="size-3 shrink-0" />
            <span className="truncate">{IN_TERMINAL}</span>
          </span>
        )
      )}
      {machine !== null && <Machine node={machine} />}
    </span>
  )
}

/** What the event stream last told of `id`. */
export function useSessionStatus(id: string): Status | undefined {
  return useApp((state) => statusOf(state.statuses, id))
}

/** How many subagents the session still runs. */
export function useSubagents(id: string): number {
  return useApp((state) => {
    const status = statusOf(state.statuses, id)
    return status === undefined ? 0 : status.subagents.length + status.more
  })
}

/** How many shell executions the session still runs, `null` where its
 * holder does not say. */
export function useShells(id: string): number | null {
  return useApp((state) => statusOf(state.statuses, id)?.shells ?? null)
}

/** The subagents the session still runs, oldest first, how many more it
 * runs than it lists, and how many shell commands it runs. */
export function SessionSubagents({ id }: { id: string }) {
  const status = useSessionStatus(id)
  const shells = status?.shells ?? 0
  if (status === undefined || (status.subagents.length === 0 && status.more === 0 && shells === 0)) {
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
      {shells > 0 && (
        <SidebarMenuSubItem
          className="flex items-center gap-1.5 px-2 py-0.5 text-xs text-muted-foreground"
          data-testid="session-shells"
        >
          <SquareTerminalIcon aria-hidden className="size-3 shrink-0" />
          {shellsLabel(shells)}
        </SidebarMenuSubItem>
      )}
    </SidebarMenuSub>
  )
}
