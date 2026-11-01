import { useEffect } from "react"

import { useApp } from "@/store"

/** How often the page asks the hub which nodes are linked, while it shows. */
export const NODES_POLL_MS = 5000

/** Keeps the hub's list of nodes current while the page is signed in, so a
 * node that links, drops or is revoked shows so everywhere the page names it.
 * The status stream's `node` events apply on top of this list; the poll
 * covers a server whose stream tells none. */
export function useNodePresence() {
  const online = useApp((state) => state.connection === "online")
  const refreshNodes = useApp((state) => state.refreshNodes)
  useEffect(() => {
    if (!online) return
    void refreshNodes()
    const poll = setInterval(() => {
      if (document.visibilityState === "visible") void refreshNodes()
    }, NODES_POLL_MS)
    return () => clearInterval(poll)
  }, [online, refreshNodes])
}
