import { createElement, type ReactNode } from "react"

import type { AskSeat } from "#web/chat/ask-actions"
import { emptySession, reduce } from "@/chat/reducer"
import type { Ask, ChatEvent, ChatSession } from "@/chat/types"
import { createAppStore, StoreContext, type AppStore } from "@/store"

export const SEAT_SESSION = "seat-session"

/** A seat that shows one ask on its own. */
export const LONE_SEAT: AskSeat = { sessionId: SEAT_SESSION, next: null, putAside: () => undefined }

/** A store that never reaches a server. */
export function quietStore(): AppStore {
  return createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: queueMicrotask,
    newPromptId: () => "prompt",
    setTimeout: () => () => undefined,
  })
}

/** The seat's session after `events`, showing `asks`, whose drafts the store keeps. */
export function seatSession(asks: readonly Ask[], events: readonly ChatEvent[] = []): ChatSession {
  return reduce(emptySession(SEAT_SESSION, null), [...events, ...asks.map((ask) => ({ type: "ask", ask }) as const)], 0)
}

/** `node` inside `store`, as the seat renders asks. */
export function seated(node: ReactNode, store: AppStore = quietStore()): ReactNode {
  return createElement(StoreContext, { value: store }, node)
}
