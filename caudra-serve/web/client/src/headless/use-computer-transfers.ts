import { useEffect } from "react"

import { running } from "@/computers/transfers"
import { useApp } from "@/store"

/** How often the page reads the transfers again while some need attention, as the hub retries them on its own. */
const ATTENTION_POLL_MS = 15_000

/** Finds the transfer running when the page opens, follows the job the page shows until it ends, and reads the
 * handoffs that need attention again while there are any. */
export function useComputerTransfers() {
  const read = useApp((state) => state.readTransfers)
  const follow = useApp((state) => state.followTransfer)
  const following = useApp((state) => (running(state.transferJob) ? state.transferJob.job : null))
  const attention = useApp((state) => state.transferSettlements.length > 0)
  useEffect(() => {
    void read()
  }, [read])
  useEffect(() => {
    if (following === null) return
    let stopped = false
    void (async () => {
      while (!stopped && (await follow()));
    })()
    return () => {
      stopped = true
    }
  }, [follow, following])
  useEffect(() => {
    if (!attention) return
    const timer = setInterval(() => void read(), ATTENTION_POLL_MS)
    return () => clearInterval(timer)
  }, [read, attention])
}
