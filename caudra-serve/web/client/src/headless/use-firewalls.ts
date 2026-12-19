import { useEffect } from "react"

import type { NodeId } from "@/lib/node"
import { nodeComputers, nodeFirewalls, useApp, type NodeFirewalls } from "@/store"

/** What the page read of `node`'s firewalls, read again each time its computers are listed while `watching`. */
export function useNodeFirewalls(node: NodeId, watching = true): NodeFirewalls {
  const refresh = useApp((state) => state.refreshFirewalls)
  const listing = useApp((state) => nodeComputers(state, node).listing)
  useEffect(() => {
    if (watching) void refresh(node)
  }, [refresh, node, watching, listing])
  return useApp((state) => nodeFirewalls(state, node))
}
