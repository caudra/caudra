import { createContext, useContext, useMemo, useRef, useSyncExternalStore } from "react"

import { EMPTY_TRANSCRIPT } from "@/chat/reducer"
import type { TranscriptSource } from "@/chat/transcript"
import { NO_USAGE, type Turn } from "@/chat/turns"
import type { ChatItem, ChatSession, Subagent, Transcript } from "@/chat/types"
import { StoreContext, taskWaiting, useApp } from "@/store"

import { delegatedAt } from "@/chat/children/session"
import { childAsking, childStanding, DELEGATING_TOOL, type Standing } from "@/chat/children/standing"

/** The session whose children the rows around them belong to, read piece by piece. */
export interface ParentSource {
  sessionId: string
  subscribe: (heard: () => void) => () => void
  get: () => ChatSession | undefined
}

const NEVER_CHANGES = () => () => undefined
const NO_CALLS: readonly string[] = []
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

/** The child the call `item`, shown in the session `callSessionId`, started,
 * where it is a delegating call that started one. Call ids are unique only
 * within a session, and an older server's `spawned` does not say which
 * session's call started a child, so only a delegating call is looked up. */
export function useDelegated(item: ChatItem | undefined, callSessionId: string | undefined): string | undefined {
  return useDelegatedAt(item?.type === "tool" && item.call.toolName === DELEGATING_TOOL ? item.id : null, callSessionId)
}

/** The child the delegating call `callId`, shown in the session `callSessionId`, started, where it started one. */
export function useDelegatedAt(callId: string | null, callSessionId: string | undefined): string | undefined {
  return useParent((session) => (callId === null || session === undefined ? undefined : delegatedAt(session, callSessionId ?? session.id, callId)))
}

export function useSubagent(subagentId: string): Subagent | undefined {
  return useParent((session) => session?.subagents.find((row) => row.id === subagentId))
}

/** How the child `subagentId` stands, as its card and its view say it: by
 * its row, else by the row its `listed` task makes of it. */
export function useStanding(subagentId: string, listed?: Subagent): Standing {
  const subagent = useSubagent(subagentId) ?? listed
  const asking = useParent((session) => childAsking(session, subagentId))
  const sessionId = useContext(ParentContext)?.sessionId
  const waiting = useApp((state) => (sessionId === undefined ? null : taskWaiting(state, sessionId, subagentId)))
  return useMemo(() => childStanding(subagent, asking, waiting), [subagent, asking, waiting])
}

/** The conversation of the child `subagentId`, as a transcript its rows read. */
export function childTranscript(parent: ParentSource, subagentId: string): TranscriptSource {
  return { subscribe: parent.subscribe, get: () => parent.get()?.childConversations[subagentId]?.shown ?? EMPTY_TRANSCRIPT }
}

/** The calls the parent was told the child `subagentId` made, as one turn its
 * rows read, for a child whose own conversation this page cannot read. */
export function projectedTranscript(parent: ParentSource, subagentId: string): TranscriptSource {
  let held: { session: ChatSession; shown: Transcript } | null = null
  return {
    subscribe: parent.subscribe,
    get: () => {
      const session = parent.get()
      if (session === undefined) return EMPTY_TRANSCRIPT
      if (held?.session === session) return held.shown
      const turn: Turn = { id: subagentId, prompt: null, items: session.children[subagentId] ?? NO_CALLS, state: "finished", startedAt: null, endedAt: null, usage: NO_USAGE }
      const turns = { order: [subagentId], byId: { [subagentId]: turn }, owner: {}, revs: { [subagentId]: session.revision }, minted: 0 }
      held = { session, shown: { entities: session.entities, turns, children: session.children, openCalls: session.openCalls, revision: session.revision } }
      return held.shown
    },
  }
}
