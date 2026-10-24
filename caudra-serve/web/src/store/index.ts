import { createContext, useContext } from "react"
import { useStore } from "zustand"
import { createStore, type StoreApi } from "zustand/vanilla"

import { createChatSlice, type ChatDeps, type ChatState } from "@/store/chat"
import { createShellSlice, type ShellState } from "@/store/shell"

export * from "@/store/chat"
export * from "@/store/shell"

/** The page's one store: the server connection and the chat over it. */
export type AppState = ShellState & ChatState
export type AppStore = StoreApi<AppState>
export type StoreDeps = ChatDeps

export function createAppStore(deps: StoreDeps): AppStore {
  const store = createStore<AppState>()((...slice) => ({
    ...createShellSlice(deps.fetch, deps.storage)(...slice),
    ...createChatSlice(deps)(...slice),
  }))
  store.subscribe((state, previous) => {
    if (state.connection === "online" && previous.connection !== "online") {
      state.resume()
    }
  })
  return store
}

export const StoreContext = createContext<AppStore | null>(null)

export function useApp<T>(select: (state: AppState) => T): T {
  const store = useContext(StoreContext)
  if (store === null) {
    throw new Error("useApp needs a StoreContext provider")
  }
  return useStore(store, select)
}
