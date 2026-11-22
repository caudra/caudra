import type { Interrupted } from "@/acp/meta"
import { interruptedDetail, interruptedTitle } from "@/chat/interrupted"
import { Notice } from "#web/components/surfaces/notice"

/** Says what a restart cut off in the session, until a turn starts. */
export function InterruptedBanner({ interrupted }: { interrupted: Interrupted }) {
  return (
    <Notice tone="warning" data-testid="interrupted-notice">
      <p className="font-medium">{interruptedTitle(interrupted)}</p>
      <p>{interruptedDetail(interrupted)}</p>
    </Notice>
  )
}
