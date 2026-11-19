import { HistoryIcon } from "lucide-react"

import type { Interrupted } from "@/acp/meta"
import { interruptedDetail, interruptedTitle } from "@/chat/interrupted"
import { Alert, AlertDescription, AlertTitle } from "#web/components/ui/alert"

/** Says what a restart cut off in the session, until a turn starts. */
export function InterruptedBanner({ interrupted }: { interrupted: Interrupted }) {
  return (
    <Alert data-testid="interrupted-notice">
      <HistoryIcon />
      <AlertTitle>{interruptedTitle(interrupted)}</AlertTitle>
      <AlertDescription>{interruptedDetail(interrupted)}</AlertDescription>
    </Alert>
  )
}
