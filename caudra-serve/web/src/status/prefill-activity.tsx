import type { ReactNode } from "react"

import { NO_PREFILL, shownWait, type Prefill } from "@/chat/prefill"
import { PrefillMeter } from "#web/status/prefill"
import { useWaitText, WaitText } from "#web/status/request-wait"

/** Where the conversation's request stands before its answer: what the provider has read of the
 * prompt, or what the request waits for. `idle` stands in while there is neither. */
export function PrefillActivity({ prefill = NO_PREFILL, idle = null }: { prefill?: Prefill; idle?: ReactNode }) {
  const wait = shownWait(prefill)
  const waiting = useWaitText(wait)
  const { progress, rate } = prefill
  if (progress === null && waiting === null) return idle
  return (
    <span className="status-activity" data-activity="working">
      <span className="status-dot" aria-hidden />
      {progress !== null ? <PrefillMeter progress={progress} perSecond={rate.perSecond} /> : <WaitText wait={wait} text={waiting!} />}
    </span>
  )
}
