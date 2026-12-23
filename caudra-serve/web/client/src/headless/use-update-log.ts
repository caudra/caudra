import { useEffect, useRef, useState } from "react"

import { appendLog, EMPTY_LOG, type UpdateLog } from "@/computers/updates"
import type { NodeId } from "@/lib/node"
import { useApp } from "@/store"

const POLL_MS = 1000

/** What the latest update of computer `id` on `node` printed, read again each second while `live`. */
export function useUpdateLog(node: NodeId, id: string, live: boolean): UpdateLog {
  const updatesApi = useApp((state) => state.updatesApi)
  const [log, setLog] = useState(EMPTY_LOG)
  const next = useRef(0)
  useEffect(() => {
    let stopped = false
    let timer: ReturnType<typeof setTimeout> | undefined
    const read = async () => {
      let more = false
      try {
        const after = next.current
        const part = await updatesApi(node).log(id, after)
        if (stopped) return
        next.current = part.next
        more = part.next < part.end
        setLog((known) => appendLog(known, part, after))
      } catch (error) {
        if (stopped) return
        console.debug("Caudra did not read an update's log", error)
        setLog((known) => ({ ...known, failed: true }))
      }
      if (more) void read()
      else if (live) timer = setTimeout(() => void read(), POLL_MS)
    }
    void read()
    return () => {
      stopped = true
      clearTimeout(timer)
    }
  }, [updatesApi, node, id, live])
  return log
}
