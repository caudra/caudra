import { createContext, useContext, useMemo, useRef, useSyncExternalStore } from "react"

import { EMPTY_TRANSCRIPT } from "@/chat/reducer"
import type { TranscriptSource } from "@/chat/transcript"
import type { ChatItem, ChatSession, Subagent } from "@/chat/types"
import { StoreContext } from "@/store"

import type { ChildConversation } from "./reconcile"
import { childAsking, childStanding, DELEGATING_TOOL, type Standing } from "./standing"

/** The session whose children the rows around them belong to, read piece by piece. */
export interface ParentSource {
  sessionId: string
  subscribe: (heard: () => void) => () => void
  get: () => ChatSession | undefined
}

const NEVER_CHANGES = () => () => undefined
export const ParentContext = createContext<ParentSource | null>(null)

/** The store's session `sessionId`, as the parent of the children its rows name. */
export function useParentSource(sessionId: string): ParentSource {
  const store = useContext(StoreContext)!
  return useMemo(() => ({ sessionId, subscribe: store.subscribe, get: () => store.getState().sessions[sessionId] }), [store, sessionId])
}

/** What `pick` reads of the parent session around the component, or of none. */
export function useParent<T>(pick: (session: ChatSession | undefined) => T, same: (a: T, b: T) => boolean = Object.is): T {
  const source = useContext(ParentContext)
  const held = useRef<{ value: T } | null>(null)
  const read = () => {
    const next = pick(source?.get())
    if (held.current !== null && same(held.current.value, next)) return held.current.value
    held.current = { value: next }
    return next
  }
  return useSyncExternalStore(source?.subscribe ?? NEVER_CHANGES, read, read)
}

/** The child the call `item` started, where it is a delegating call that
 * started one. Call ids are unique only within a session, and `spawned` does
 * not say which session's call started a child, so only a delegating call is
 * looked up. */
export function useDelegated(item: ChatItem | undefined): string | undefined {
  const callId = item?.type === "tool" && item.call.toolName === DELEGATING_TOOL ? item.id : null
  return useParent((session) => (callId === null ? undefined : session?.delegations[callId]))
}

export function useSubagent(subagentId: string): Subagent | undefined {
  return useParent((session) => session?.subagents.find((row) => row.id === subagentId))
}

/** How the child `subagentId` stands, as its card and its view say it. */
export function useStanding(subagentId: string): Standing {
  const subagent = useSubagent(subagentId)
  const asking = useParent((session) => childAsking(session, subagentId))
  return useMemo(() => childStanding(subagent, asking), [subagent, asking])
}

export function useConversation(subagentId: string): ChildConversation | undefined {
  return useParent((session) => session?.childConversations[subagentId])
}

/** The conversation of the child `subagentId`, as a transcript its rows read. */
export function childTranscript(parent: ParentSource, subagentId: string): TranscriptSource {
  return { subscribe: parent.subscribe, get: () => parent.get()?.childConversations[subagentId]?.shown ?? EMPTY_TRANSCRIPT }
}
