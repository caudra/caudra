import { createContext, useContext, useSyncExternalStore } from "react"
import { useStore } from "zustand"
import { devtools } from "zustand/middleware"
import { createStore, type StoreApi } from "zustand/vanilla"

import type { StoredText } from "@/chat/outbox"
import { createIncognito, type Incognito, type OpenIncognitoSocket } from "@/incognito/client"
import { SILENT, type Notifier } from "@/lib/notifier"
import { envClient, type EnvClient } from "@/env/api"
import { libraryClient, type LibraryClient } from "@/library/api"
import { providersClient } from "@/providers/api"
import { providerAccountsWriter, fetchProviderAccounts, refreshProviderAccounts, type ProviderAccountsWriter } from "@/provider-accounts/api"
import type { ProviderAccountsClient } from "@/provider-accounts/fleet"
import { hubProviderAccountsClient, type HubProviderAccountsClient } from "@/hub-provider-accounts/api"
import { limitsClient, type LimitsClient } from "@/limits/api"
import { mcpClient, type McpClient } from "@/mcp-servers/api"
import { memoryClient, type MemoryClient } from "@/memory/api"
import { modelsClient, type ModelsClient } from "@/models/api"
import { usageClient, type UsageClient } from "@/usage/api"
import { speedClient } from "@/speed/api"
import { efficiencyClient, type EfficiencyClient } from "@/efficiency/api"
import { settingsClient, type SettingsClient } from "@/settings/api"
import { createSetupSlice, type SetupState } from "@/store/setup"
import { BUNDLE_VERSION } from "@/lib/version"
import { sessionAttention, workingOrder } from "@/sessions/organization"
import { createActivitySlice, type ActivitySourcesState } from "@/store/activity"
import { createAppsSlice, type AppsState } from "@/store/apps"
import { createChatSlice, type ChatDeps, type ChatState } from "@/store/chat"
import { createBoardSlice, type BoardState } from "@/store/board"
import { createBrowserSlice, type BrowserState } from "@/store/browser"
import { createBtwSlice, type BtwState } from "@/store/btw"
import { createCenterSlice, type CenterState } from "@/store/center"
import { createChangesSlice, type ChangesState } from "@/store/changes"
import { createCompareSlice, type CompareState } from "@/store/compare"
import { createComputersSlice, type ComputersState } from "@/store/computers"
import { createComputerUpdatesSlice, type ComputerUpdatesState } from "@/store/computer-updates"
import { createComputerTransfersSlice, type ComputerTransfersState } from "@/store/computer-transfers"
import { createFirewallsSlice, type FirewallsState } from "@/store/firewalls"
import { createComposerSlice, type ComposerState } from "@/store/composer"
import { createControlsSlice, type ControlsState } from "@/store/controls"
import { createConnectSlice, type ConnectState, type PageLocation } from "@/store/connect"
import { createDevicesSlice, type DevicesState } from "@/store/devices"
import { createDocsSlice, type DocsState } from "@/store/docs"
import { createHubProjectsSlice, type HubProjectsState } from "@/store/hub-projects"
import { createInboxSlice, type InboxState } from "@/store/inbox"
import { createMessagingSlice, type MessagingState } from "@/store/messaging"
import { createIntegrationsSlice, type IntegrationsState } from "@/store/integrations"
import { createIntelSlice, type IntelState } from "@/store/intel"
import { createNodesSlice, type NodesState } from "@/store/nodes"
import { createNotificationsSlice, type NotificationsState } from "@/store/notifications"
import { createOfflineSlice, type OfflineState } from "@/store/offline"
import { createProjectsSlice, type ProjectsState } from "@/store/projects"
import { createRecentFilesSlice, type RecentFilesState } from "@/store/recent-files"
import { createQuotaSlice, type QuotaState } from "@/attention/quota-store"
import { createReviewSlice, type ReviewState } from "@/store/review"
import { createSendTargetsSlice, type SendTargetsState } from "@/store/send-targets"
import { createSeenSlice, heardWaiting, lookedSessions, type SeenState } from "@/store/seen"
import { createSessionHostsSlice, type SessionHostsState } from "@/store/session-hosts"
import { createSessionsSlice, type SessionsDeps, type SessionsState } from "@/store/sessions"
import { createShellSlice, type ShellState } from "@/store/shell"
import { createSpacesSlice, type SpacesState } from "@/store/spaces"
import { createStatusSlice, type StatusDeps, type StatusState } from "@/store/status"
import { createTerminalsSlice, type TerminalDeps, type TerminalsState } from "@/store/terminals"
import { createWatchSlice, type WatchState } from "@/store/watch"
import { createWebhooksSlice, type WebhooksState } from "@/store/webhooks"

const DEVTOOLS_NAME = "caudra"
const NO_PAGE = "The store needs the page's location, as no browser gives one"

export * from "@/store/activity"
export * from "@/store/apps"
export * from "@/store/chat"
export * from "@/store/board"
export * from "@/store/browser"
export * from "@/store/btw"
export * from "@/store/center"
export * from "@/store/changes"
export * from "@/store/compare"
export * from "@/store/computers"
export * from "@/store/computer-updates"
export * from "@/store/computer-transfers"
export * from "@/store/firewalls"
export * from "@/store/composer"
export * from "@/store/controls"
export * from "@/store/devices"
export * from "@/store/docs"
export * from "@/store/hub-projects"
export * from "@/store/inbox"
export * from "@/store/nodes"
export * from "@/store/notifications"
export * from "@/store/offline"
export * from "@/store/projects"
export * from "@/store/recent-files"
export * from "@/store/seen"
export * from "@/store/send-targets"
export * from "@/store/session-hosts"
export * from "@/store/sessions"
export * from "@/store/shell"
export * from "@/store/spaces"
export * from "@/store/status"
export * from "@/store/terminals"
export * from "@/store/watch"
export * from "@/store/webhooks"

/** The page's one store: the server connection, the chat over it, the
 * sessions the sidebar lists, the projects and worktrees it groups them
 * under, what each session does, the terminals beside the chat, the
 * browsers signed in, the nodes linked, the hub's webhook tokens, and the
 * mail waiting on its owner. */
export type AppState = ShellState &
  SetupState &
  ActivitySourcesState &
  AppsState &
  BoardState &
  BrowserState &
  BtwState &
  CenterState &
  ChangesState &
  CompareState &
  ComputersState &
  ComputerUpdatesState &
  ComputerTransfersState &
  FirewallsState &
  ComposerState &
  ControlsState &
  ConnectState &
  ChatState &
  SessionsState &
  SessionHostsState &
  ProjectsState &
  RecentFilesState &
  QuotaState &
  ReviewState &
  SendTargetsState &
  SeenState &
  SpacesState &
  StatusState &
  TerminalsState &
  DevicesState &
  IntegrationsState &
  IntelState &
  DocsState &
  HubProjectsState &
  NodesState &
  NotificationsState &
  OfflineState &
  WebhooksState &
  WatchState &
  MessagingState &
  InboxState & {
    incognito: Incognito
    providerAccountsClient: ProviderAccountsClient
    providerAccountsWriter: ProviderAccountsWriter
    settingsClient: SettingsClient
    limitsClient: LimitsClient
    modelsClient: ModelsClient
    hubProviderAccountsClient: HubProviderAccountsClient
    mcpClient: McpClient
    envClient: EnvClient
    libraryClient: LibraryClient
    memoryClient: MemoryClient
    providersClient: ReturnType<typeof providersClient>
    usageClient: UsageClient
    speedClient: ReturnType<typeof speedClient>
    efficiencyClient: EfficiencyClient
  }
export type AppStore = StoreApi<AppState>
export type StoreDeps = ChatDeps &
  Pick<SessionsDeps, "tabStorage"> &
  Partial<Pick<TerminalDeps, "openTerminalSocket">> &
  Partial<Pick<StatusDeps, "bundleVersion" | "bundleBuild" | "announceUpdate">> & {
    /** Where the page is; the browser's own location when absent. */
    page?: PageLocation
    /** How the store tells the user something; nothing when absent. */
    notify?: Notifier
    beforeSignOut?: () => Promise<void>
    openIncognitoSocket?: OpenIncognitoSocket
    /** Optional storage for the session list and transcripts to show offline. */
    snapshotCache?: StoredText
  }

/** The client core is checked without the DOM, so it only knows `PageLocation`. */
function browserPage(): PageLocation {
  const { location } = globalThis as unknown as { location?: PageLocation }
  if (location === undefined) throw new Error(NO_PAGE)
  return location
}

export function createAppStore(storeDeps: StoreDeps): AppStore {
  const page = storeDeps.page ?? browserPage()
  const notify = storeDeps.notify ?? SILENT
  const deps = { ...storeDeps, page, notify, server: page }
  const store = createStore<AppState>()(devtools((...slice) => ({
    incognito: createIncognito({ ...deps, signedOut: () => slice[1]().reached("signed-out") }),
    providerAccountsClient: {
      list: (node, signal) => fetchProviderAccounts(deps.fetch, deps.storage, node, signal),
      refresh: (node, signal) => refreshProviderAccounts(deps.fetch, deps.storage, node, signal),
    },
    providerAccountsWriter: providerAccountsWriter(deps.fetch, deps.storage),
    settingsClient: settingsClient(deps.fetch, deps.storage),
    limitsClient: limitsClient(deps.fetch, deps.storage),
    modelsClient: modelsClient(deps.fetch, deps.storage),
    hubProviderAccountsClient: hubProviderAccountsClient(deps.fetch, deps.storage),
    mcpClient: mcpClient(deps.fetch, deps.storage),
    envClient: envClient(deps.fetch, deps.storage),
    libraryClient: libraryClient(deps.fetch, deps.storage),
    memoryClient: memoryClient(deps.fetch, deps.storage),
    providersClient: providersClient(deps.fetch, deps.storage),
    usageClient: usageClient(deps.fetch, deps.storage),
    speedClient: speedClient(deps.fetch, deps.storage),
    efficiencyClient: efficiencyClient(deps.fetch, deps.storage),
    ...createShellSlice(deps.fetch, deps.storage)(...slice),
    ...createSetupSlice(deps.fetch, deps.storage)(...slice),
    ...createActivitySlice()(...slice),
    ...createAppsSlice(deps.fetch, deps.storage)(...slice),
    ...createBoardSlice(deps.fetch, deps.storage, notify)(...slice),
    ...createBrowserSlice(deps.storage)(...slice),
    ...createBtwSlice()(...slice),
    ...createCenterSlice(deps.storage, deps.tabStorage)(...slice),
    ...createChangesSlice()(...slice),
    ...createCompareSlice(...slice),
    ...createComputersSlice(deps.fetch, deps.storage)(...slice),
    ...createComputerUpdatesSlice(deps.fetch, deps.storage)(...slice),
    ...createComputerTransfersSlice(deps.fetch, deps.storage)(...slice),
    ...createFirewallsSlice(deps.fetch, deps.storage)(...slice),
    ...createChatSlice(deps)(...slice),
    ...createComposerSlice(deps.fetch, deps.storage, notify)(...slice),
    ...createControlsSlice()(...slice),
    ...createConnectSlice(deps.fetch, deps.storage, page)(...slice),
    ...createSessionsSlice(deps)(...slice),
    ...createSessionHostsSlice(deps.fetch, deps.storage)(...slice),
    ...createProjectsSlice(deps.fetch, deps.storage)(...slice),
    ...createRecentFilesSlice(deps.storage)(...slice),
    ...createQuotaSlice(...slice),
    ...createReviewSlice(...slice),
    ...createSendTargetsSlice(deps.storage)(...slice),
    ...createSeenSlice(deps.fetch, deps.storage)(...slice),
    ...createSpacesSlice(deps.fetch, deps.storage)(...slice),
    ...createStatusSlice({ bundleVersion: BUNDLE_VERSION, bundleBuild: null, announceUpdate: notify.update, ...deps })(...slice),
    ...createTerminalsSlice(deps)(...slice),
    ...createDevicesSlice(deps.fetch, deps.storage, deps.beforeSignOut)(...slice),
    ...createDocsSlice(deps.fetch, deps.storage)(...slice),
    ...createHubProjectsSlice(deps.fetch, deps.storage)(...slice),
    ...createIntegrationsSlice(deps.fetch, deps.storage)(...slice),
    ...createIntelSlice(deps.storage)(...slice),
    ...createNodesSlice(deps.fetch, deps.storage)(...slice),
    ...createNotificationsSlice(deps.fetch, deps.storage, notify)(...slice),
    ...createOfflineSlice(deps.snapshotCache)(...slice),
    ...createWebhooksSlice(deps.fetch, deps.storage)(...slice),
    ...createInboxSlice(deps.fetch, deps.storage)(...slice),
    ...createMessagingSlice(deps.fetch, deps.storage)(...slice),
    ...createWatchSlice(deps)(...slice),
  }), { enabled: deps.dev ?? false, name: DEVTOOLS_NAME }))
  store.subscribe((state, previous) => {
    if (state.commissionViews !== previous.commissionViews) {
      for (const view of Object.values(state.commissionViews)) if (view !== previous.commissionViews[view.id]) state.heardCommission(view)
    }
    for (const id of Object.keys(state.reviewNotes)) {
      if (state.sessions[id]?.readiness === "closed" || (previous.sessions[id] && !state.sessions[id]) || state.connection === "signed-out") state.discardReview(id)
    }
    if (state.connection === "online" && previous.connection !== "online") {
      state.resume()
      state.followEvents()
      void state.refreshLooked()
      void state.refreshWebhooks()
      void state.refreshSessionHosts()
      void state.refreshApps()
    }
    if (state.statuses !== previous.statuses || state.known !== previous.known || state.cardLinks !== previous.cardLinks) state.linkSavedLaunches()
    if (state.statuses !== previous.statuses || state.sessions !== previous.sessions) {
      const ids = new Set([...Object.keys(state.statuses), ...Object.keys(state.sessions)])
      const order = workingOrder(state.workingOrder, [...ids].filter((id) => sessionAttention(state, id) === "working"))
      if (order !== state.workingOrder) store.setState({ workingOrder: order })
      const waiting = heardWaiting(state, state.heardWaiting, Date.now())
      if (waiting !== state.heardWaiting) store.setState({ heardWaiting: waiting })
    }
    if (state.center !== previous.center || state.activeSessionId !== previous.activeSessionId || state.statuses !== previous.statuses) {
      const before = lookedSessions(previous)
      const now = lookedSessions(state)
      for (const id of new Set([...before, ...now])) {
        const finished = previous.statuses[id]?.state === "working" && state.statuses[id]?.state !== "working"
        if (before.has(id) !== now.has(id) || (now.has(id) && finished)) state.markLooked(id)
      }
    }
    if (state.connection === "signed-out" && previous.connection !== "signed-out") {
      state.incognito.discardAll()
      state.stopEvents()
      state.clearInboxSummary()
      store.setState({ appsListing: null, appsError: null, chatError: null, listError: null, devicesError: null, docsError: null, hubProjectsError: null, nodesError: null, webhooksError: null, sessionHostsError: null, spacesError: null, spaceItemsError: null, inboxError: null, search: null })
    }
  })
  return store
}

export const StoreContext = createContext<AppStore | null>(null)

export function subscribeWhen(store: AppStore, changed: (next: AppState, previous: AppState) => boolean) {
  const readers = new Set<() => void>()
  let stop: (() => void) | undefined
  return (read: () => void) => {
    stop ??= store.subscribe((next, previous) => {
      if (changed(next, previous)) for (const notify of readers) notify()
    })
    readers.add(read)
    return () => {
      readers.delete(read)
      if (readers.size === 0) {
        stop?.()
        stop = undefined
      }
    }
  }
}

export function watchFields<K extends keyof AppState>(...keys: K[]) {
  const subscriptions = new WeakMap<AppStore, ReturnType<typeof subscribeWhen>>()
  return function useFields<T>(select: (state: Pick<AppState, K>) => T): T {
    const store = useContext(StoreContext)!
    let subscribe = subscriptions.get(store)
    if (!subscribe) {
      subscribe = subscribeWhen(store, (next, previous) => keys.some(key => next[key] !== previous[key]))
      subscriptions.set(store, subscribe)
    }
    return useSyncExternalStore(subscribe, () => select(store.getState()), () => select(store.getInitialState()))
  }
}

export function useApp<T>(select: (state: AppState) => T): T {
  const store = useContext(StoreContext)
  if (store === null) {
    throw new Error("useApp needs a StoreContext provider")
  }
  return useStore(store, select)
}
