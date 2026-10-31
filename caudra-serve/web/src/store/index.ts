import { createContext, useContext } from "react"
import { useStore } from "zustand"
import { createStore, type StoreApi } from "zustand/vanilla"

import { createChatSlice, type ChatDeps, type ChatState } from "@/store/chat"
import { createComposerSlice, type ComposerState } from "@/store/composer"
import { createDevicesSlice, type DevicesState } from "@/store/devices"
import { createProjectsSlice, type ProjectsState } from "@/store/projects"
import { createSessionsSlice, type SessionsState } from "@/store/sessions"
import { createShellSlice, type ShellState } from "@/store/shell"
import { createStatusSlice, type StatusState } from "@/store/status"
import { createTerminalsSlice, type TerminalDeps, type TerminalsState } from "@/store/terminals"

export * from "@/store/chat"
export * from "@/store/composer"
export * from "@/store/devices"
export * from "@/store/projects"
export * from "@/store/sessions"
export * from "@/store/shell"
export * from "@/store/status"
export * from "@/store/terminals"

/** The page's one store: the server connection, the chat over it, the
 * sessions the sidebar lists, the projects and worktrees it groups them
 * under, what each session does, the terminals beside the chat, and the
 * browsers signed in. */
export type AppState = ShellState &
  ComposerState &
  ChatState &
  SessionsState &
  ProjectsState &
  StatusState &
  TerminalsState &
  DevicesState
export type AppStore = StoreApi<AppState>
export type StoreDeps = ChatDeps & Partial<Pick<TerminalDeps, "openTerminalSocket" | "tabStorage">>

export function createAppStore(deps: StoreDeps): AppStore {
  const store = createStore<AppState>()((...slice) => ({
    ...createShellSlice(deps.fetch, deps.storage)(...slice),
    ...createChatSlice(deps)(...slice),
    ...createComposerSlice(deps.fetch, deps.storage)(...slice),
    ...createSessionsSlice(deps.fetch, deps.storage)(...slice),
    ...createProjectsSlice(deps.fetch, deps.storage)(...slice),
    ...createStatusSlice(deps)(...slice),
    ...createTerminalsSlice(deps)(...slice),
    ...createDevicesSlice(deps.fetch, deps.storage)(...slice),
  }))
  store.subscribe((state, previous) => {
    if (state.sessions !== previous.sessions || state.chatConnection !== previous.chatConnection) {
      for (const sessionId of Object.keys(state.queuedPrompts)) state.drainQueue(sessionId)
    }
    if (state.connection === "online" && previous.connection !== "online") {
      state.resume()
      state.followStatus()
    }
    if (state.connection === "signed-out" && previous.connection !== "signed-out") {
      state.stopStatus()
      store.setState({ chatError: null, listError: null, devicesError: null, search: null })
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
