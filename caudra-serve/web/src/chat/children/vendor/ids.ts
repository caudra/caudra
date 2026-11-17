/** The Vendor tier: a session whose children have no sessions of their own.
 * Their calls are projected on the parent's transcript, their card shows
 * under the call that started them, and their saved pages carry ids minted for each read. What
 * deleting this directory takes is listed in `foundation.md`, `## P5`. */
import type { SessionUpdate } from "@agentclientprotocol/sdk"

import type { ChatItem } from "@/chat/types"

/** How the server names a child's call on its parent's transcript: `<subagentId>:<callId>`. */
const PROJECTED_SEPARATOR = ":"
const CARD_PREFIX = "subagent:"

/** The key of the Vendor child `subagentId`'s card. */
export function vendorCardKey(subagentId: string): string {
  return `${CARD_PREFIX}${subagentId}`
}

/** The id the parent's transcript shows the Vendor child `subagentId`'s call `callId` under. */
export function projectedId(subagentId: string, callId: string): string {
  return `${subagentId}${PROJECTED_SEPARATOR}${callId}`
}

/** Whether `item` is a Vendor child's call the server projected on its
 * parent's transcript, which shows on its child's card rather than as a row.
 * A child with a session of its own names itself on its own calls, under their own ids. */
export function projected(item: ChatItem): boolean {
  if (item.type !== "tool" || item.call.subagentId === null) return false
  return item.id.startsWith(projectedId(item.call.subagentId, ""))
}

/** A page's messages under ids made from where they stand, since a Vendor
 * page mints new ids at each read: the same message keeps its row. */
export function positionalIds(updates: readonly SessionUpdate[], start: number): SessionUpdate[] {
  const ids = new Map<string, string>()
  return updates.map((update) => {
    if (!("messageId" in update) || typeof update.messageId !== "string") return update
    let id = ids.get(update.messageId)
    if (id === undefined) {
      id = `${start}:${ids.size}`
      ids.set(update.messageId, id)
    }
    return { ...update, messageId: id }
  })
}
