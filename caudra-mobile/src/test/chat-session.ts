import { emptySession } from "@/chat/reducer"
import { NO_TURNS, NO_USAGE, PROMPT_KEY, type Turn } from "@/chat/turns"
import type { ChatSession, MessageItem } from "@/chat/types"
import type { AppStore } from "@/store"
import { NO_CONTROLS, type SessionControls } from "@/store/controls"
import { quietStore } from "~/test/quiet-store"

export const SESSION = "s1"
const CWD = "/repo"

export function promptItem(messageId: string, text: string): MessageItem {
  return { type: "message", key: `${PROMPT_KEY}${messageId}`, role: "user", text }
}

/** A ready session whose turns each start from one of `prompts`, oldest first. */
export function sessionWith(prompts: readonly MessageItem[] = [], patch: Partial<ChatSession> = {}): ChatSession {
  const turns = prompts.map((item, index): Turn => ({ id: `turn-${index}`, prompt: item.key, items: [], state: "finished", startedAt: null, endedAt: null, usage: NO_USAGE }))
  return {
    ...emptySession(SESSION, CWD),
    readiness: "ready",
    entities: Object.fromEntries(prompts.map((item) => [item.key, item])),
    turns: {
      ...NO_TURNS,
      order: turns.map((turn) => turn.id),
      byId: Object.fromEntries(turns.map((turn) => [turn.id, turn])),
      owner: Object.fromEntries(turns.map((turn) => [turn.prompt!, turn.id])),
    },
    ...patch,
  }
}

/** A store whose chat is open on `session`, which lists `features`. */
export function openStore(session: ChatSession, features: readonly string[], controls: Partial<SessionControls> = {}): AppStore {
  const store = quietStore()
  store.setState({
    chatConnection: "open",
    sessions: { [session.id]: session },
    sessionControls: { [session.id]: { ...NO_CONTROLS, ...controls, features: [...features] } },
  })
  return store
}
