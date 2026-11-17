import { createRootRoute, createRoute, createRouter, useRouter, useRouterState, type RouterHistory } from "@tanstack/react-router"

import { App } from "@/App"
import { AppError } from "@/components/app-error"
import { panelSearch, readLayout, saveLayout, type PanelSearch, type PanelSelection } from "@/lib/layout"
import { currentSessionId } from "@/lib/typeid"
import type { AppStore, SessionRoute, TokenStorage } from "@/store"

const rootRoute = createRootRoute({ component: App, errorComponent: AppError, validateSearch: panelSearch })
const homeRoute = createRoute({ getParentRoute: () => rootRoute, path: "/" })
const sessionRoute = createRoute({ getParentRoute: () => rootRoute, path: "/sessions/$sessionId" })
const routeTree = rootRoute.addChildren([homeRoute, sessionRoute])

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
  const match = router.matchRoutes(router.latestLocation.pathname).find((match) => match.routeId === sessionRoute.id)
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
  const search = useRouterState({ select: (state) => panelSearch(state.location.search) })
  const sessionId = routedSession(router)
  const panel = search.panel ?? readLayout(localStorage, sessionId).panel
  const setPanel = (panel: PanelSelection, details: Omit<PanelSearch, "panel"> = {}) => {
    saveLayout(localStorage, sessionId, { panel })
    const next = { ...search, ...details, panel }
    if (sessionId === null) {
      void router.navigate({ to: "/", search: next, replace: true })
    } else {
      void router.navigate({ to: "/sessions/$sessionId", params: { sessionId }, search: next, replace: true })
    }
  }
  return { panel, setPanel, search, sessionId }
}
