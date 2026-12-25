import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TooltipProvider } from "#web/components/ui/tooltip"
import { ShellContext } from "#web/components/shell"
import { EVENTS_PATH } from "@/events/stream"
import { randomId } from "@/lib/random-id"
import { appRouter } from "#web/router"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import type { HostedWorkbench } from "../editors"
import type { GitStatus, Tree } from "@/workbench/schema"
import { SourceControl } from "."
import { Listings } from "../listings"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

/** Unmounts what `mountSourceControl` rendered. Each test file calls it
 * after each test, as a hook this module registered would hold only in the
 * first file that imports it. */
export function unmountAll() {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
}

/** Renders the Source Control panel over `client`, a fake that answers what
 * the test needs, with the worktree's folders listed as `children` says. */
export async function mountSourceControl(client: object, status: GitStatus, children: Record<string, Tree> = { "": { entries: [], truncated: false } }, worktree: object = {}, prepare?: (store: AppStore) => void) {
  const workbench = { status, listings: new Listings(children), loadChildren: async () => undefined, documents: {}, batch: { sequence: 0, moved: 0, paths: new Set(), git: false, all: false }, settle: async () => undefined, refresh: async () => undefined }
  const hosted = { worktree: { id: "w1", root: "/repo", ...worktree }, client: { worktreeId: "w1", ...client }, workbench } as unknown as HostedWorkbench
  return mountInApp(<SourceControl hosted={hosted} shown />, prepare)
}

/** Renders `node` with a store and a router at the page root, as the app does,
 * after `prepare` sets the store up. */
export async function mountInApp(node: ReactNode, prepare: (store: AppStore) => void = () => undefined) {
  const store = createAppStore({
    fetch: async (path) => (path === EVENTS_PATH ? new Promise<Response>(() => undefined) : Response.json(path === "/api/integrations" ? { integrations: [], connections: [] } : [])),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: randomId,
    setTimeout: () => () => undefined,
  })
  prepare(store)
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
  await router.load()
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}>
        <ShellContext.Provider value={{ openPalette: () => {}, newSession: () => {}, openHelp: () => {}, openDevices: () => {}, openProviderAccounts: () => {}, openNodes: () => {}, openSettings: () => {}, openIntegrations: () => {}, openApps: () => {}, openConnect: () => {}, openPush: () => {}, openMessaging: () => {}, openBudget: () => {}, openWebhooks: () => {}, openInbox: () => {}, openIssues: () => {}, askRestart: () => {} }}>
          <TooltipProvider>{node}</TooltipProvider>
        </ShellContext.Provider>
      </StoreContext.Provider>
    </RouterContextProvider>
  ))
  return { store, router }
}
