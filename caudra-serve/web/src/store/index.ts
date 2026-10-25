import { createContext, useContext } from "react"
import { useStore } from "zustand"
import { createStore, type StoreApi } from "zustand/vanilla"

import { createChatSlice, type ChatDeps, type ChatState } from "@/store/chat"
import { createProjectsSlice, type ProjectsState } from "@/store/projects"
import { createSessionsSlice, type SessionsState } from "@/store/sessions"
import { createShellSlice, type ShellState } from "@/store/shell"

export * from "@/store/chat"
export * from "@/store/projects"
export * from "@/store/sessions"
export * from "@/store/shell"

/** The page's one store: the server connection, the chat over it, the
 * sessions the sidebar lists, and the projects and worktrees it groups
 * them under. */
export type AppState = ShellState & ChatState & SessionsState & ProjectsState
export type AppStore = StoreApi<AppState>
export type StoreDeps = ChatDeps

export function createAppStore(deps: StoreDeps): AppStore {
  const store = createStore<AppState>()((...slice) => ({
    ...createShellSlice(deps.fetch, deps.storage)(...slice),
    ...createChatSlice(deps)(...slice),
    ...createSessionsSlice(deps.fetch, deps.storage)(...slice),
    ...createProjectsSlice(deps.fetch, deps.storage)(...slice),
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
