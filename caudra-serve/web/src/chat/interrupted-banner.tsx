import { HistoryIcon } from "lucide-react"

import type { Interrupted } from "@/acp/meta"
import { Alert, AlertDescription, AlertTitle } from "#web/components/ui/alert"

/** The titles Caudra's TUI gives the same notice. */
export const RESUMED_TITLE = "Resumed after interruption"
export const NOT_RESUMED_TITLE = "Interrupted when Caudra stopped"
export const TURN_CONTINUES = "The turn continues with your next prompt."
export const NEW_TURN_TOLD = "Your next prompt starts a new turn that is told what was cut off."

function counted(count: number, one: string): string {
  return count === 1 ? `1 ${one}` : `${count} ${one}s`
}

export function interruptedTitle({ resumed }: Interrupted): string {
  return resumed ? RESUMED_TITLE : NOT_RESUMED_TITLE
}

/** What a restart cut off, whether its tasks restarted, and what the next
 * prompt does: continue the cut-off turn, or start a new one told of it. */
export function interruptedDetail({ main, tasks, resumed }: Interrupted): string {
  const cutOff = [main ? "its turn" : null, tasks.length > 0 ? counted(tasks.length, "task") : null]
  const said = [`Caudra stopped while this session was working, cutting off ${cutOff.filter(Boolean).join(" and ")}.`]
  if (tasks.length > 0) {
    const [them, their] = tasks.length === 1 ? ["The task", "its"] : ["The tasks", "their"]
    said.push(resumed ? `${them} restarted from ${their} last save.` : `${them} did not restart.`)
  }
  if (!resumed) {
    said.push(NEW_TURN_TOLD)
  } else if (main) {
    said.push(TURN_CONTINUES)
  }
  return said.join(" ")
}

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
