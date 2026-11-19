import type { ChatItem } from "@/chat/types"

/** The commissions a session's own tool calls show, newest first, and the
 * messaging name the hub gave the session when it requested one, which
 * lists every commission it asked for. */
export interface Requested {
  requester: string | null
  ids: string[]
}

export function requestedIn(items: readonly ChatItem[]): Requested {
  let requester: string | null = null
  const ids: string[] = []
  for (const item of items) {
    const output = item.type === "tool" ? item.call.structured?.output : undefined
    if (output === undefined || !("Peers" in output) || output.Peers.kind !== "commission") continue
    requester = output.Peers.alias ?? requester
    const id = output.Peers.commission.id
    if (!ids.includes(id)) ids.push(id)
  }
  return { requester, ids: ids.reverse() }
}

export function sameRequested(a: Requested, b: Requested): boolean {
  return a.requester === b.requester && a.ids.length === b.ids.length && a.ids.every((id, index) => id === b.ids[index])
}
