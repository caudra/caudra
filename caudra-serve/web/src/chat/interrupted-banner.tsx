import { HistoryIcon } from "lucide-react"

import type { Interrupted } from "@/acp/meta"
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert"

export const INTERRUPTED_TITLE = "Resumed after interruption"
export const TURN_CONTINUES = "The turn continues with your next prompt."

function counted(count: number, one: string): string {
  return count === 1 ? `1 ${one}` : `${count} ${one}s`
}

/** What a restart cut off, whether its tasks restarted, and that the turn
 * continues with the next prompt. */
export function interruptedDetail({ main, tasks, resumed }: Interrupted): string {
  const cutOff = [main ? "its turn" : null, tasks.length > 0 ? counted(tasks.length, "task") : null]
  const said = [`Caudra stopped while this session was working, cutting off ${cutOff.filter(Boolean).join(" and ")}.`]
  if (tasks.length > 0) {
    const [them, their] = tasks.length === 1 ? ["The task", "its"] : ["The tasks", "their"]
    said.push(resumed ? `${them} restarted from ${their} last save.` : `${them} did not restart.`)
  }
  if (main) {
    said.push(TURN_CONTINUES)
  }
  return said.join(" ")
}

/** Says what a restart cut off in the session, until its next turn starts. */
export function InterruptedBanner({ interrupted }: { interrupted: Interrupted }) {
  return (
    <Alert data-testid="interrupted-notice">
      <HistoryIcon />
      <AlertTitle>{INTERRUPTED_TITLE}</AlertTitle>
      <AlertDescription>{interruptedDetail(interrupted)}</AlertDescription>
    </Alert>
  )
}
