import { brief } from "@/chat/budget"
import { lastTurn } from "@/chat/turns"
import type { ChatSession } from "@/chat/types"

export const NEEDS_ANSWER = "Caudra needs your answer."
export const TURN_FINISHED = "Caudra finished."

export function turnAnnouncement(
  session: ChatSession,
  wasRunning: boolean,
  hadAsks: number
): string | null {
  if (session.asks.length > hadAsks) return NEEDS_ANSWER
  if (!wasRunning || session.turn !== null) return null
  const reply = lastTurn(session.turns)
    ?.items.map((key) => session.entities[key])
    .findLast((item) => item.type === "message" && item.role === "agent")
  return reply?.type === "message" && reply.text.trim()
    ? `${TURN_FINISHED} ${brief(reply.text)}`
    : TURN_FINISHED
}
