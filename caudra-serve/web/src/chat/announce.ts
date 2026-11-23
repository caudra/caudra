import { brief } from "@/chat/budget"
import { isSecretAsk } from "@/chat/question"
import { lastTurn } from "@/chat/turns"
import type { ChatSession } from "@/chat/types"

export const NEEDS_ANSWER = "Caudra needs your answer."
export const NEEDS_SECRET = "Caudra needs a secret."
export const TURN_FINISHED = "Caudra finished."
export const TURN_FAILED = "Caudra stopped with an error."
export const TURN_CANCELLED = "Turn cancelled."

/** What a screen reader hears as the turn moves: an ask that came, or how
 * the turn ended and the start of what it said. */
export function turnAnnouncement(
  session: ChatSession,
  wasRunning: boolean,
  hadAsks: number
): string | null {
  if (session.asks.length > hadAsks) return session.asks.slice(hadAsks).some(isSecretAsk) ? NEEDS_SECRET : NEEDS_ANSWER
  if (!wasRunning || session.turn !== null) return null
  const items = lastTurn(session.turns)?.items.map((key) => session.entities[key]) ?? []
  const last = items.at(-1)
  if (last?.type === "notice" && last.ended === "error") return `${TURN_FAILED} ${brief(last.text)}`
  if (last?.type === "notice" && last.ended === "stopped") return TURN_CANCELLED
  const reply = items.findLast((item) => item?.type === "message" && item.role === "agent")
  return reply?.type === "message" && reply.text.trim()
    ? `${TURN_FINISHED} ${brief(reply.text)}`
    : TURN_FINISHED
}
