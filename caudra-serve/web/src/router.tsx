import { createRootRoute, createRoute, createRouter, useRouter, useRouterState, type RouterHistory } from "@tanstack/react-router"

import { App } from "#web/App"
import { AppError } from "#web/components/app-error"
import { panelSearch, readLayout, saveLayout, type PanelSearch, type PanelSelection } from "#web/lib/layout"
import { randomId } from "@/lib/random-id"
import { currentSessionId } from "@/lib/typeid"
import { NEW_SESSION_PATH, parsePromptLink } from "@/navigation/prompt-link"
import type { AppStore, SessionRoute, TokenStorage } from "@/store"

const rootRoute = createRootRoute({ component: App, errorComponent: AppError, validateSearch: panelSearch })
const homeRoute = createRoute({ getParentRoute: () => rootRoute, path: "/" })
const sessionRoute = createRoute({ getParentRoute: () => rootRoute, path: "/sessions/$sessionId" })
const newSessionRoute = createRoute({ getParentRoute: () => rootRoute, path: `/${NEW_SESSION_PATH}` })
const routeTree = rootRoute.addChildren([homeRoute, sessionRoute, newSessionRoute])

export function appRouter(history?: RouterHistory) {
  return createRouter({ routeTree, history, defaultPreload: false })
}

export type AppRouter = ReturnType<typeof appRouter>
declare module "@tanstack/react-router" {
  interface Register { router: AppRouter }
}

/** The session the address names, a link from before ids had prefixes
 * included. */
export function routedSession(router: AppRouter): string | null {
  return sessionAt(router, router.latestLocation.pathname)
}

function sessionAt(router: AppRouter, pathname: string): string | null {
  const match = router.matchRoutes(pathname).find((match) => match.routeId === sessionRoute.id)
  return match ? currentSessionId((match.params as { sessionId: string }).sessionId) : null
}

export function routerSessionRoute(router: AppRouter, storage: TokenStorage): SessionRoute {
  return {
    read: () => routedSession(router),
    write: (sessionId, takesOver = false) => {
      const routed = routedSession(router)
      if (routed === sessionId) return
      void router.navigate({
        to: "/sessions/$sessionId",
        params: { sessionId },
        search: { panel: readLayout(storage, sessionId).panel },
        replace: takesOver && routed === null,
      })
    },
  }
}

/** Opens a new session tab offering the prompt that a `/new?prompt=…` address
 * carries, on the node it names, then leaves the address for Home. The prompt
 * waits for the user to start the session. */
export function takePromptLink(router: AppRouter, store: AppStore, address: string) {
  const link = parsePromptLink(address)
  if (link?.kind !== "new") return
  const node = link.node === undefined ? {} : { node: link.node }
  store.getState().openCenterTab({ kind: "chat-new", nonce: randomId(), ...node, prompt: link.prompt }, { focus: true })
  void router.navigate({ to: "/", replace: true })
}

export function syncSessionRoute(router: AppRouter, store: AppStore) {
  let previous = router.latestLocation.pathname
  return router.subscribe("onResolved", () => {
    const pathname = router.latestLocation.pathname
    if (pathname === previous) return
    previous = pathname
    if (store.getState().connection === "online") store.getState().resume()
  })
}

/** Opens a session's chat, in the panel it last showed. */
export function useOpenSession(): (sessionId: string) => void {
  const router = useRouter()
  return (sessionId) => routerSessionRoute(router, localStorage).write(sessionId)
}

/** Shows the home route in the panel the page shows now, leaving any open session. */
export function useLeaveSession(): () => void {
  const router = useRouter()
  const { panel } = usePanel()
  return () => {
    if (routedSession(router) !== null) void router.navigate({ to: "/", search: { panel } })
  }
}

export function usePanel() {
  const router = useRouter()
  const search = useRouterState({ select: (state) => panelSearch(state.location.search), structuralSharing: true })
  const pathname = useRouterState({ select: (state) => state.location.pathname })
  const sessionId = sessionAt(router, pathname)
  const panel = search.panel ?? readLayout(localStorage, sessionId).panel
  const setPanel = (panel: PanelSelection, details: Omit<PanelSearch, "panel"> = {}) => showPanel(router, panel, details)
  return { panel, setPanel, search, sessionId }
}

/** Shows a panel, from a component that may render outside the router, as in its own tests, where it shows nothing. */
export function useShowPanel() {
  const router = useRouter({ warn: false }) as AppRouter | undefined
  return (panel: PanelSelection, details: Omit<PanelSearch, "panel"> = {}) => { if (router) showPanel(router, panel, details) }
}

/** Shows `panel` for the address the router is at when called, so a
 * `setPanel` made before a navigation stays the same function after it. */
function showPanel(router: AppRouter, panel: PanelSelection, details: Omit<PanelSearch, "panel">) {
  const sessionId = routedSession(router)
  saveLayout(localStorage, sessionId, { panel })
  const search = { ...panelSearch(router.latestLocation.search), ...details, panel }
  if (sessionId === null) {
    void router.navigate({ to: "/", search, replace: true })
  } else {
    void router.navigate({ to: "/sessions/$sessionId", params: { sessionId }, search, replace: true })
  }
}
