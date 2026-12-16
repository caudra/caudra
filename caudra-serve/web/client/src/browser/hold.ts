import type { ClientMessage, TabHold } from "./schema"

/** Who waits for a held tab when the server knows no title for its session. */
export const THE_AGENT = "The agent"

/** What the banner over a tab or desktop, the `held` thing, the user holds says: who waits for it,
 * and why when the agent asked. */
export function holdText(hold: TabHold, held = "tab") {
  const waiter = hold.title ?? THE_AGENT
  return hold.reason ? `${waiter} asks: ${hold.reason}` : `You're driving. ${waiter} is waiting for this ${held}.`
}

/** The hand-back of a held tab, carrying `note` unless it is blank. */
export function handBack(note: string): ClientMessage {
  const trimmed = note.trim()
  return trimmed ? { type: "handBack", note: trimmed } : { type: "handBack" }
}
