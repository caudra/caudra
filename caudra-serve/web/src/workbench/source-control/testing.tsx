import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TooltipProvider } from "@/components/ui/tooltip"
import { EVENTS_PATH } from "@/events/stream"
import { randomId } from "@/lib/random-id"
import { appRouter } from "@/router"
import { createAppStore, StoreContext } from "@/store"
import type { HostedWorkbench } from "../editors"
import type { GitStatus } from "../schema"
import { SourceControl } from "."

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

/** Renders the Source Control panel over `client`, a fake that answers what the test needs. */
export async function mountSourceControl(client: object, status: GitStatus) {
  const workbench = { status, documents: {}, batch: { sequence: 0, paths: new Set(), git: false, all: false }, settle: async () => undefined, refresh: async () => undefined }
  const hosted = { worktree: { id: "w1", root: "/repo" }, client: { worktreeId: "w1", ...client }, workbench } as unknown as HostedWorkbench
  const store = createAppStore({
    fetch: async (path) => (path === EVENTS_PATH ? new Promise<Response>(() => undefined) : Response.json([])),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: randomId,
    setTimeout: () => () => undefined,
  })
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
  await router.load()
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}><TooltipProvider><SourceControl hosted={hosted} /></TooltipProvider></StoreContext.Provider>
    </RouterContextProvider>
  ))
  return store
}
