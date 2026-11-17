import { createContext, useContext } from "react"
import { useStore } from "zustand"
import { devtools } from "zustand/middleware"
import { createStore, type StoreApi } from "zustand/vanilla"

import { BUNDLE_VERSION } from "@/lib/version"
import { updateToast } from "@/lib/toast"
import { images } from "@/media/image-store"
import { sessionAttention, workingOrder } from "@/sessions/organization"
import { createChatSlice, type ChatDeps, type ChatState } from "@/store/chat"
import { createBoardSlice, type BoardState } from "@/store/board"
import { createBrowserSlice, type BrowserState } from "@/store/browser"
import { createBtwSlice, type BtwState } from "@/store/btw"
import { createCenterSlice, type CenterState } from "@/store/center"
import { createChangesSlice, type ChangesState } from "@/store/changes"
import { createComposerSlice, type ComposerState } from "@/store/composer"
import { createControlsSlice, type ControlsState } from "@/store/controls"
import { createConnectSlice, type ConnectState, type PageLocation } from "@/store/connect"
import { createDevicesSlice, type DevicesState } from "@/store/devices"
import { createDocsSlice, type DocsState } from "@/store/docs"
import { createIntegrationsSlice, type IntegrationsState } from "@/store/integrations"
import { createIntelSlice, type IntelState } from "@/store/intel"
import { createNodesSlice, type NodesState } from "@/store/nodes"
import { createProjectsSlice, type ProjectsState } from "@/store/projects"
import { createReviewSlice, type ReviewState } from "@/store/review"
import { createSessionsSlice, type SessionsDeps, type SessionsState } from "@/store/sessions"
import { createShellSlice, type ShellState } from "@/store/shell"
import { createStatusSlice, type StatusDeps, type StatusState } from "@/store/status"
import { createTerminalsSlice, type TerminalDeps, type TerminalsState } from "@/store/terminals"

const DEVTOOLS_NAME = "caudra"

export * from "@/store/chat"
export * from "@/store/board"
export * from "@/store/browser"
export * from "@/store/btw"
export * from "@/store/center"
export * from "@/store/changes"
export * from "@/store/composer"
export * from "@/store/controls"
export * from "@/store/devices"
export * from "@/store/docs"
export * from "@/store/nodes"
export * from "@/store/projects"
export * from "@/store/sessions"
export * from "@/store/shell"
export * from "@/store/status"
export * from "@/store/terminals"

/** The page's one store: the server connection, the chat over it, the
 * sessions the sidebar lists, the projects and worktrees it groups them
 * under, what each session does, the terminals beside the chat, the
 * browsers signed in, and the nodes linked. */
export type AppState = ShellState &
  BoardState &
  BrowserState &
  BtwState &
  CenterState &
  ChangesState &
  ComposerState &
  ControlsState &
  ConnectState &
  ChatState &
  SessionsState &
  ProjectsState &
  ReviewState &
  StatusState &
  TerminalsState &
  DevicesState &
  IntegrationsState &
  IntelState &
  DocsState &
  NodesState
export type AppStore = StoreApi<AppState>
export type StoreDeps = ChatDeps &
  Pick<SessionsDeps, "tabStorage"> &
  Partial<Pick<TerminalDeps, "openTerminalSocket">> &
  Partial<Pick<StatusDeps, "bundleVersion" | "bundleBuild" | "announceUpdate">> & { page?: PageLocation }

export function createAppStore(deps: StoreDeps): AppStore {
  const store = createStore<AppState>()(devtools((...slice) => ({
    ...createShellSlice(deps.fetch, deps.storage)(...slice),
    ...createBoardSlice(deps.fetch, deps.storage)(...slice),
    ...createBrowserSlice(deps.storage)(...slice),
    ...createBtwSlice()(...slice),
    ...createCenterSlice(deps.storage, deps.tabStorage)(...slice),
    ...createChangesSlice()(...slice),
    ...createChatSlice(deps)(...slice),
    ...createComposerSlice(deps.fetch, deps.storage)(...slice),
    ...createControlsSlice()(...slice),
    ...createConnectSlice(deps.fetch, deps.storage, deps.page)(...slice),
    ...createSessionsSlice(deps)(...slice),
    ...createProjectsSlice(deps.fetch, deps.storage)(...slice),
    ...createReviewSlice(...slice),
    ...createStatusSlice({ bundleVersion: BUNDLE_VERSION, bundleBuild: null, announceUpdate: updateToast, ...deps })(...slice),
    ...createTerminalsSlice(deps)(...slice),
    ...createDevicesSlice(deps.fetch, deps.storage)(...slice),
    ...createDocsSlice(deps.fetch, deps.storage)(...slice),
    ...createIntegrationsSlice(deps.fetch, deps.storage)(...slice),
    ...createIntelSlice(deps.storage)(...slice),
    ...createNodesSlice(deps.fetch, deps.storage)(...slice),
  }), { enabled: import.meta.env?.DEV ?? false, name: DEVTOOLS_NAME }))
  store.subscribe((state, previous) => {
    for (const id of Object.keys(state.reviewNotes)) {
      if (state.sessions[id]?.readiness === "closed" || (previous.sessions[id] && !state.sessions[id]) || state.connection === "signed-out") state.discardReview(id)
    }
    if (state.connection === "online" && previous.connection !== "online") {
      state.resume()
      state.followEvents()
    }
    if (state.statuses !== previous.statuses || state.known !== previous.known || state.cardLinks !== previous.cardLinks) state.linkSavedLaunches()
    if (state.statuses !== previous.statuses || state.sessions !== previous.sessions) {
      const ids = new Set([...Object.keys(state.statuses), ...Object.keys(state.sessions)])
      const order = workingOrder(state.workingOrder, [...ids].filter((id) => sessionAttention(state, id) === "working"))
      if (order !== state.workingOrder) store.setState({ workingOrder: order })
    }
    if (state.connection === "signed-out" && previous.connection !== "signed-out") {
      state.stopEvents()
      images.clear()
      store.setState({ chatError: null, listError: null, devicesError: null, docsError: null, nodesError: null, search: null })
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
