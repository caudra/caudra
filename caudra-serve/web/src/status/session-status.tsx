import { CloudOffIcon, TerminalIcon, type LucideIcon } from "lucide-react"

import { MachineMark } from "#web/nodes/machine-mark"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { SessionStatus as Status } from "@/events/stream"
import { isLocalNode, nodeLabel, OFFLINE, useApp, type AppState } from "@/store"

export const IN_TERMINAL = "in terminal"
export const STOPPING = "Stopping"

export function terminalOn(machine: string): string {
  return `terminal on ${machine}`
}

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

/** The machine a session is on, or the terminal there that holds it. */
function Machine({ node, terminal }: { node: NodeId; terminal: boolean }) {
  const label = useApp((state) => nodeLabel(state, node))
  return (
    <span className="flex min-w-0 items-center gap-1">
      {terminal ? <TerminalIcon aria-hidden className="size-3 shrink-0" /> : <MachineMark node={node} className="size-3" />}
      <span className="truncate" data-testid="status-node">
        {terminal ? terminalOn(label) : label}
      </span>
    </span>
  )
}

/** An icon that says `words` to a screen reader only. */
function QuietMark({ icon: Icon, words }: { icon: LucideIcon; words: string }) {
  return (
    <span className="flex shrink-0 items-center">
      <Icon aria-hidden className="size-3 shrink-0" />
      <span className="sr-only">{words}</span>
    </span>
  )
}

/** Where a session is, when that is more than this server: the other
 * machine that lists or holds it, and a terminal that has it open. A process
 * of the server's own machine names no machine, and a terminal on another
 * one shows as that machine's. A linked node's session whose holder went
 * offline may still run there, so it says only that. A `quiet` one marks the
 * terminal and the lost holder by icon alone. */
export function SessionHolder({ id, node, quiet = false }: { id: string; node: NodeId; quiet?: boolean }) {
  const status = useSessionStatus(id)
  const held = useApp((state) => heldWhileNotLive(state, id))
  const terminal = useApp((state) => heldInTerminal(state, id))
  const owner = status?.held_by?.node ?? (node === SELF_NODE ? null : node)
  const machine = useApp((state) => (owner === null || isLocalNode(state, owner) ? null : owner))
  const offline = status?.offline === true
  const remoteTerminal = !offline && machine !== null && status?.held_by?.kind === "tui"
  const localTerminal = terminal && !remoteTerminal
  if (!offline && !terminal && machine === null) {
    return null
  }
  return (
    <span
      className="flex min-w-3 shrink items-center gap-1.5 overflow-hidden"
      data-testid="session-status"
      data-holder={status?.holder ?? (held ? "terminal" : undefined)}
      data-offline={offline || undefined}
    >
      {quiet && (offline || localTerminal) ? (
        <QuietMark icon={offline ? CloudOffIcon : TerminalIcon} words={offline ? OFFLINE : IN_TERMINAL} />
      ) : offline ? (
        <span className="flex min-w-0 items-center gap-1">
          <CloudOffIcon aria-hidden className="size-3 shrink-0" />
          <span className="truncate">{OFFLINE}</span>
        </span>
      ) : (
        localTerminal && (
          <span className="flex min-w-0 items-center gap-1">
            <TerminalIcon aria-hidden className="size-3 shrink-0" />
            <span className="truncate">{IN_TERMINAL}</span>
          </span>
        )
      )}
      {machine !== null && <Machine node={machine} terminal={remoteTerminal} />}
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
