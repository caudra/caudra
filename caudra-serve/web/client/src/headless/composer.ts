import type { Readiness } from "@/chat/types"
import { baseName } from "@/lib/paths"

export const HELD_PLACEHOLDER = "Open in another process. Take it over or close it there to continue."
export const CLOSED_PLACEHOLDER = "Closed. Reopen it to go on."
export const REOPEN = "Reopen"
export const SEND_FAILED = "The message could not be sent. Check the connection and try again."
const COMPACT_COMMAND = "/compact"
const COMPACT_WAITS = "/compact cannot wait in this session's queue. Send it once the run ends."

/** Why the composer takes no text, or null while it does: the session is held elsewhere or closed. */
export function lockedText(readiness: Readiness): string | null {
  if (readiness === "held") return HELD_PLACEHOLDER
  return readiness === "closed" ? CLOSED_PLACEHOLDER : null
}

export function closedNotice(worktree: string): string {
  return `This chat closed so its worktree, ${baseName(worktree)}, could be removed.`
}

/** What a prompt the store would not send says. */
export function unsentText(running: boolean, text: string): string {
  return running && text.trim().startsWith(COMPACT_COMMAND) ? COMPACT_WAITS : SEND_FAILED
}
