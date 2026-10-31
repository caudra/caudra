import type { ChatSession } from "@/chat/types"

export function rewoundSession(session: ChatSession, messageId: string): ChatSession | null {
  const index = session.items.findIndex((item) => item.key === `user:${messageId}`)
  if (index < 0) return null
  const items = session.items.slice(0, index)
  return {
    ...session,
    items,
    positions: Object.fromEntries(items.map((item, index) => [item.key, index])),
    plan: [],
    subagents: [],
    usage: null,
    failure: null
  }
}
