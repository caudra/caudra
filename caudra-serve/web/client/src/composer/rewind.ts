import { sessionBefore } from "@/chat/reducer"
import type { ChatSession } from "@/chat/types"

export function rewoundSession(session: ChatSession, messageId: string): ChatSession | null {
  const before = sessionBefore(session, `user:${messageId}`)
  return before && { ...before, plan: [], subagents: [], usage: null, failure: null }
}
