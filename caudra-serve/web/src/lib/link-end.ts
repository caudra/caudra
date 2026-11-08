/** Why the server ended a linked node's socket for good: the node was
 * revoked or its policy denied the socket, or its link protocol does not
 * match the server's. The page connects again only once asked to. */
export type LinkEnd = "refused" | "version"

/** The node's link dropped, was slow or was replaced by a newer one: the
 * page connects again on its own, as after any drop. */
export const LINK_LOST_CLOSE = 4001
export const LINK_REFUSED_CLOSE = 4003
export const LINK_VERSION_CLOSE = 4006

const ENDS: Record<number, LinkEnd> = {
  [LINK_REFUSED_CLOSE]: "refused",
  [LINK_VERSION_CLOSE]: "version",
}

export const LINK_END_TEXT: Record<LinkEnd, string> = {
  refused: "This machine was revoked, or its policy refused the connection. Link it again to use it here.",
  version: "This machine's Caudra speaks another link protocol than the server's. Update one of them, then reload.",
}

export function linkEnd(code: number): LinkEnd | null {
  return Object.hasOwn(ENDS, code) ? ENDS[code] : null
}
