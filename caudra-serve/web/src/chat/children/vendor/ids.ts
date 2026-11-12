/** The Vendor tier: a session whose children have no sessions of their own.
 * Their calls are projected on the parent's transcript, their card is a
 * timeline row, and their saved pages carry ids minted for each read. What
 * deleting this directory takes is listed in `foundation.md`, `## P5`. */
import type { SessionUpdate } from "@agentclientprotocol/sdk"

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
