import { useEffect } from "react"

import type { NodeId } from "@/lib/node"
import { nodeUpdate, useApp, type NodeUpdate } from "@/store"

const POLL_MS = 1000

/** The update job the page shows for `node`: while `watching`, the one running there once the page opens, read again
 * each second until it ends. */
export function useComputerUpdate(node: NodeId, watching: boolean): NodeUpdate | null {
  const attach = useApp((state) => state.attachComputerUpdate)
  const read = useApp((state) => state.readComputerUpdate)
  const shown = useApp((state) => nodeUpdate(state, node))
  const polled = watching && shown !== null && !shown.job.finished ? shown.job.job : null
  useEffect(() => {
    if (watching) void attach(node)
  }, [attach, node, watching])
  useEffect(() => {
    if (polled === null) return
    let stopped = false
    let timer: ReturnType<typeof setTimeout> | undefined
    const poll = async () => {
      await read(node)
      if (!stopped) timer = setTimeout(() => void poll(), POLL_MS)
    }
    timer = setTimeout(() => void poll(), POLL_MS)
    return () => {
      stopped = true
      clearTimeout(timer)
    }
  }, [read, node, polled])
  return shown
}
