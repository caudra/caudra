/** Why the server ended a linked node's socket for good: the node was
 * revoked or its policy denied the socket, the hub removed it, or its link
 * protocol does not match the server's. The page connects again only once
 * asked to. */
export type LinkEnd = "refused" | "removed" | "version"

/** The node's link dropped, was slow or was replaced by a newer one: the
 * page connects again on its own, as after any drop. */
export const LINK_LOST_CLOSE = 4001
/** The node turned its link off: the hub lists it offline next, though
 * that word may come before or after the close. */
export const LINK_DISABLED_CLOSE = 1008
export const LINK_REFUSED_CLOSE = 4003
export const LINK_VERSION_CLOSE = 4006
export const LINK_REMOVED_CLOSE = 4007

const ENDS: Record<number, LinkEnd> = {
  [LINK_REFUSED_CLOSE]: "refused",
  [LINK_VERSION_CLOSE]: "version",
  [LINK_REMOVED_CLOSE]: "removed",
}

export const LINK_END_TEXT: Record<LinkEnd, string> = {
  refused: "This machine was revoked, or its policy refused the connection. Link it again to use it here.",
  removed: "This server removed this machine. Invite it again to use it here.",
  version: "This machine's Caudra speaks another link protocol than the server's. Update one of them, then reload.",
}

export function linkEnd(code: number): LinkEnd | null {
  return Object.hasOwn(ENDS, code) ? ENDS[code] : null
}
