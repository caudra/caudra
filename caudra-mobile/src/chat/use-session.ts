import { useContext, useRef, useSyncExternalStore } from "react"

import type { ChatSession } from "@/chat/types"
import { StoreContext } from "@/store"

/** What `pick` reads of the store's session `sessionId`, kept while `same` says it did not change. */
export function useSession<T>(sessionId: string, pick: (session: ChatSession | undefined) => T, same: (a: T, b: T) => boolean): T {
  const store = useContext(StoreContext)!
  const held = useRef<{ value: T } | null>(null)
  const read = () => {
    const next = pick(store.getState().sessions[sessionId])
    if (held.current !== null && same(held.current.value, next)) return held.current.value
    held.current = { value: next }
    return next
  }
  return useSyncExternalStore(store.subscribe, read, read)
}
