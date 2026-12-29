import { createRootRoute, createRoute, createRouter, lazyRouteComponent, redirect, useRouter, useRouterState, type ParsedLocation, type RouterHistory } from "@tanstack/react-router"

import { App } from "#web/App"
import { appSearch } from "#web/apps/manage/address"
import { computersSearch } from "#web/computers/address"
import { AppError } from "#web/components/app-error"
import { PageError } from "#web/components/region"
import { NODE_SECTIONS, type NodeSection } from "@/nodes/fleet"
import { fleetSearch, panelSearch, readLayout, saveLayout, type PanelSearch, type PanelSelection } from "#web/lib/layout"
import { memorySearch } from "#web/memory/links"
import { MESSAGING_PATH, messagingSearch } from "#web/messaging/search"
import { randomId } from "@/lib/random-id"
import { nodeIdSchema, SELF_NODE, type NodeId } from "@/lib/node"
import { currentSessionId } from "@/lib/typeid"
import { NEW_SESSION_PATH, parsePromptLink } from "@/navigation/prompt-link"
import { validateUsageSearch } from "@/usage/query"
import { isSignedIn } from "#web/lib/server-status"
import { spacesSearch } from "#web/spaces/search"
import { OVERVIEW, pageAddress, pageNamed, type SpacePageId } from "#web/spaces/space-pages"
import { ALL_SPACES } from "@/spaces/api"
import { useApp, type AppStore, type SessionRoute, type TokenStorage } from "@/store"

const HOME = "/"
/** Where a node page's section sits in its path: `/nodes/<node>/<section>`. */
const NODE_SECTION_SEGMENT = 3
/** The page that shows what a tab of the old Spaces page did, which had every space at one address. The other tab, and an
 * address without one, showed the limits. */
const OLD_SPACES_TABS: Record<string, SpacePageId> = { contents: "memory", activity: "activity" }
const rootRoute = createRootRoute({ component: App, errorComponent: AppError })
const workspaceRoute = createRoute({ getParentRoute: () => rootRoute, id: "workspace", validateSearch: panelSearch })
const homeRoute = createRoute({ getParentRoute: () => workspaceRoute, path: HOME })
const sessionRoute = createRoute({ getParentRoute: () => workspaceRoute, path: "/sessions/$sessionId" })
const newSessionRoute = createRoute({ getParentRoute: () => workspaceRoute, path: `/${NEW_SESSION_PATH}` })
const nodePages = () => import("#web/fleet/node-pages")
const hubPages = () => import("#web/fleet/hub-pages")
const fleetRoute = createRoute({ getParentRoute: () => rootRoute, id: "fleet", component: lazyRouteComponent(() => import("#web/fleet/layout"), "FleetLayout"), validateSearch: fleetSearch })
/** The pages of a space and those that show every space, which take the place of the chat and leave the sidebar where it is. */
const spacePageRoute = createRoute({ getParentRoute: () => rootRoute, id: "space-page", component: lazyRouteComponent(() => import("#web/spaces/page-layout"), "SpacePageLayout"), validateSearch: fleetSearch })
const nodesRoute = createRoute({ getParentRoute: () => fleetRoute, path: "/nodes", component: lazyRouteComponent(nodePages, "NodesPage") })
const usageRoute = createRoute({
  getParentRoute: () => fleetRoute,
  path: "/usage",
  validateSearch: validateUsageSearch,
  staticData: { wide: true },
  component: lazyRouteComponent(() => import("#web/usage/usage-page"), "UsagePage"),
})
const nodeRoute = createRoute({ getParentRoute: () => fleetRoute, path: "/nodes/$node", component: lazyRouteComponent(nodePages, "NodePage") })
const nodeIndexRoute = createRoute({
  getParentRoute: () => nodeRoute,
  path: "/",
  beforeLoad: ({ params }) => {
    throw redirect({ to: "/nodes/$node/overview", params, replace: true })
  },
})
const nodeOverviewRoute = createRoute({ getParentRoute: () => nodeRoute, path: "overview", component: lazyRouteComponent(nodePages, "NodeOverviewPage") })
const nodeUsageRoute = createRoute({
  getParentRoute: () => nodeRoute,
  path: "usage",
  validateSearch: validateUsageSearch,
  staticData: { wide: true },
  component: lazyRouteComponent(() => import("#web/usage/usage-page"), "NodeUsagePage"),
})
const nodeModelsRoute = createRoute({ getParentRoute: () => nodeRoute, path: "models", component: lazyRouteComponent(nodePages, "NodeModelsPage") })
const nodeProvidersRoute = createRoute({ getParentRoute: () => nodeRoute, path: "providers", component: lazyRouteComponent(nodePages, "NodeProvidersPage") })
const nodeMcpRoute = createRoute({ getParentRoute: () => nodeRoute, path: "mcp", component: lazyRouteComponent(nodePages, "NodeMcpPage") })
const nodeEnvRoute = createRoute({ getParentRoute: () => nodeRoute, path: "env", component: lazyRouteComponent(nodePages, "NodeEnvPage") })
const nodeLibraryRoute = createRoute({ getParentRoute: () => nodeRoute, path: "library", component: lazyRouteComponent(nodePages, "NodeLibraryPage") })
const nodeMemoryRoute = createRoute({ getParentRoute: () => nodeRoute, path: "memory", validateSearch: memorySearch, component: lazyRouteComponent(nodePages, "NodeMemoryPage") })
const nodeMemoryCollectionRoute = createRoute({ getParentRoute: () => nodeRoute, path: "memory/$collection", component: lazyRouteComponent(nodePages, "NodeMemoryCollectionPage") })
const nodeMemoryNoteRoute = createRoute({ getParentRoute: () => nodeRoute, path: "memory/$collection/notes/$name", component: lazyRouteComponent(nodePages, "NodeMemoryNotePage") })
const nodeSettings = lazyRouteComponent(nodePages, "NodeSettingsPage")
const nodeSettingsRoute = createRoute({ getParentRoute: () => nodeRoute, path: "settings", component: nodeSettings })
const nodeSettingsSectionRoute = createRoute({ getParentRoute: () => nodeRoute, path: "settings/$section", component: nodeSettings })
const hubProvidersRoute = createRoute({ getParentRoute: () => fleetRoute, path: "/hub/providers", component: lazyRouteComponent(() => import("#web/hub-provider-accounts/providers-page"), "HubProvidersPage") })
const hubMcpRoute = createRoute({ getParentRoute: () => fleetRoute, path: "/hub/mcp", component: lazyRouteComponent(() => import("#web/mcp-servers/hub-page"), "HubMcpPage") })
const hubEnvRoute = createRoute({ getParentRoute: () => fleetRoute, path: "/hub/env", component: lazyRouteComponent(() => import("#web/env/hub-page"), "HubEnvPage") })
const hubLibraryRoute = createRoute({ getParentRoute: () => fleetRoute, path: "/hub/library", component: lazyRouteComponent(() => import("#web/library/hub-page"), "HubLibraryPage") })
const hubMemoryRoute = createRoute({ getParentRoute: () => spacePageRoute, path: "/hub/memory", validateSearch: memorySearch, component: lazyRouteComponent(() => import("#web/memory/collections-page"), "HubMemoryPage") })
const hubMemoryCollectionRoute = createRoute({ getParentRoute: () => spacePageRoute, path: "/hub/memory/$collection", component: lazyRouteComponent(() => import("#web/memory/collection-page"), "HubCollectionPage") })
const hubMemoryNoteRoute = createRoute({ getParentRoute: () => spacePageRoute, path: "/hub/memory/$collection/notes/$name", component: lazyRouteComponent(() => import("#web/memory/note-page"), "HubNotePage") })
const hubProjectsRoute = createRoute({ getParentRoute: () => fleetRoute, path: "/hub/projects", component: lazyRouteComponent(() => import("#web/hub-projects/projects-page"), "HubProjectsPage") })
/** Leads the addresses of the old Spaces page to the page that shows the same now, with the dialog and the docs that were
 * open. */
const oldSpacesRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: "/hub/spaces",
  beforeLoad: ({ location }) => {
    const { space, tab, ...kept } = location.search as Record<string, unknown>
    const isOverview = space === undefined && tab === undefined && kept.edit === undefined
    const page = pageNamed(OLD_SPACES_TABS[String(tab)] ?? "limits")
    throw redirect({ to: isOverview ? OVERVIEW : pageAddress(page, String(space ?? ALL_SPACES)), search: kept, replace: true })
  },
})
const spacesOverviewRoute = createRoute({ getParentRoute: () => spacePageRoute, path: OVERVIEW, validateSearch: spacesSearch, staticData: { wide: true }, component: lazyRouteComponent(() => import("#web/spaces/overview-page"), "SpacesOverviewPage") })
/** A space at an address without a page, or with one there is not, shows its limits. */
const spaceRoute = createRoute({
  getParentRoute: () => spacePageRoute,
  path: "/spaces/$space/$",
  beforeLoad: ({ params: { space } }) => {
    throw redirect({ to: "/spaces/$space/limits", params: { space }, replace: true })
  },
})
const spaceMemoryRoute = createRoute({ getParentRoute: () => spacePageRoute, path: "/spaces/$space/memory", validateSearch: memorySearch, component: lazyRouteComponent(() => import("#web/memory/collections-page"), "HubMemoryPage") })
const spaceAgentsRoute = createRoute({ getParentRoute: () => spacePageRoute, path: "/spaces/$space/agents", validateSearch: messagingSearch, staticData: { wide: true }, component: lazyRouteComponent(() => import("#web/messaging/page"), "MessagingPage") })
const spaceComputersRoute = createRoute({ getParentRoute: () => spacePageRoute, path: "/spaces/$space/computers", validateSearch: computersSearch, component: lazyRouteComponent(() => import("#web/computers/computers-page"), "ComputersPage") })
const spaceAppsRoute = createRoute({ getParentRoute: () => spacePageRoute, path: "/spaces/$space/apps", component: lazyRouteComponent(() => import("#web/apps/manage/apps-page"), "AppsPage") })
const spaceSecretsRoute = createRoute({ getParentRoute: () => spacePageRoute, path: "/spaces/$space/secrets", component: lazyRouteComponent(() => import("#web/spaces/secrets-page"), "SecretsPage") })
const spaceLimitsRoute = createRoute({ getParentRoute: () => spacePageRoute, path: "/spaces/$space/limits", validateSearch: spacesSearch, component: lazyRouteComponent(() => import("#web/spaces/limits-page"), "LimitsPage") })
const spaceActivityRoute = createRoute({ getParentRoute: () => spacePageRoute, path: "/spaces/$space/activity", validateSearch: spacesSearch, component: lazyRouteComponent(() => import("#web/spaces/activity-page"), "ActivityPage") })
const hubSecretsRoute = createRoute({ getParentRoute: () => spacePageRoute, path: "/hub/secrets", component: lazyRouteComponent(() => import("#web/spaces/secrets-page"), "SecretsPage") })
const devicesRoute = createRoute({ getParentRoute: () => fleetRoute, path: "/hub/devices", component: lazyRouteComponent(hubPages, "DevicesPage") })
const integrationsRoute = createRoute({ getParentRoute: () => fleetRoute, path: "/hub/integrations", component: lazyRouteComponent(hubPages, "IntegrationsPage") })
const connectRoute = createRoute({ getParentRoute: () => fleetRoute, path: "/hub/connect", component: lazyRouteComponent(hubPages, "ConnectPage") })
const pushRoute = createRoute({ getParentRoute: () => fleetRoute, path: "/hub/push", component: lazyRouteComponent(hubPages, "PushPage") })
const sessionHostsRoute = createRoute({ getParentRoute: () => fleetRoute, path: "/hub/session-hosts", component: lazyRouteComponent(() => import("#web/session-hosts/page"), "SessionHostsPage") })
const messagingRoute = createRoute({
  getParentRoute: () => spacePageRoute,
  path: MESSAGING_PATH,
  validateSearch: messagingSearch,
  staticData: { wide: true },
  component: lazyRouteComponent(() => import("#web/messaging/page"), "MessagingPage"),
})
const appsRoute = createRoute({ getParentRoute: () => spacePageRoute, path: "/hub/apps", component: lazyRouteComponent(() => import("#web/apps/manage/apps-page"), "AppsPage") })
const appRoute = createRoute({ getParentRoute: () => spacePageRoute, path: "/hub/apps/$name", validateSearch: appSearch, component: lazyRouteComponent(() => import("#web/apps/manage/app-detail"), "AppDetailRoute") })
const computersRoute = createRoute({ getParentRoute: () => spacePageRoute, path: "/hub/computers", validateSearch: computersSearch, component: lazyRouteComponent(() => import("#web/computers/computers-page"), "ComputersPage") })
const computerRoute = createRoute({ getParentRoute: () => spacePageRoute, path: "/hub/computers/$node/$name", component: lazyRouteComponent(() => import("#web/computers/computer-detail"), "ComputerDetailRoute") })
const templateRoute = createRoute({ getParentRoute: () => spacePageRoute, path: "/hub/computers/$node/templates/$template", component: lazyRouteComponent(() => import("#web/computers/template-page"), "TemplateRoute") })
/** An app's UI on a page of its own, which the workspace stays behind as it does for a fleet page. */
const appPageRoute = createRoute({ getParentRoute: () => rootRoute, path: "/app/$name", component: lazyRouteComponent(() => import("#web/apps/app-page"), "AppPage") })
const routeTree = rootRoute.addChildren([
  appPageRoute,
  oldSpacesRoute,
  spacePageRoute.addChildren([
    spacesOverviewRoute,
    spaceRoute,
    spaceMemoryRoute,
    spaceAgentsRoute,
    spaceComputersRoute,
    spaceAppsRoute,
    spaceSecretsRoute,
    spaceLimitsRoute,
    spaceActivityRoute,
    hubSecretsRoute,
    hubMemoryRoute,
    hubMemoryCollectionRoute,
    hubMemoryNoteRoute,
    messagingRoute,
    appsRoute,
    appRoute,
    computersRoute,
    computerRoute,
    templateRoute,
  ]),
  workspaceRoute.addChildren([homeRoute, sessionRoute, newSessionRoute]),
  fleetRoute.addChildren([
    nodesRoute,
    usageRoute,
    nodeRoute.addChildren([nodeIndexRoute, nodeOverviewRoute, nodeUsageRoute, nodeProvidersRoute, nodeModelsRoute, nodeMcpRoute, nodeEnvRoute, nodeLibraryRoute, nodeMemoryRoute, nodeMemoryCollectionRoute, nodeMemoryNoteRoute, nodeSettingsRoute, nodeSettingsSectionRoute]),
    hubProvidersRoute,
    hubMcpRoute,
    hubEnvRoute,
    hubLibraryRoute,
    hubProjectsRoute,
    devicesRoute,
    integrationsRoute,
    connectRoute,
    pushRoute,
    sessionHostsRoute,
  ]),
])
/** The workspace address each router showed last, which a fleet page leaves the workspace at. */
const workspaceLocations = new WeakMap<AppRouter, ParsedLocation>()

export function appRouter(history?: RouterHistory) {
  const router = createRouter({ routeTree, history, defaultPreload: false, defaultErrorComponent: PageError })
  const remember = () => {
    if (!onFleetPage(router, router.latestLocation.pathname)) workspaceLocations.set(router, router.latestLocation)
  }
  remember()
  router.subscribe("onResolved", remember)
  return router
}

export type AppRouter = ReturnType<typeof appRouter>
declare module "@tanstack/react-router" {
  interface Register { router: AppRouter }
  interface StaticDataRouteOption {
    /** The page needs more width than a server page's column, as charts do. */
    wide?: boolean
  }
}

/** The pages without the sidebar. A route gets its ID only when the router is made. */
const FULL_PAGES: { id: string }[] = [fleetRoute, appPageRoute]
const matches = (router: AppRouter, pathname: string, routes: { id: string }[]) => router.matchRoutes(pathname).some((match) => routes.some(({ id }) => id === match.routeId))

/** Whether `pathname` is a page of a space, of the nodes or the hub, or an app's, which the chats stay behind. */
export function onFleetPage(router: AppRouter, pathname: string): boolean {
  return matches(router, pathname, [...FULL_PAGES, spacePageRoute])
}

/** Whether `location` is a fleet page with the Docs panel open beside it. */
function fleetDocsAt(router: AppRouter, location: Pick<ParsedLocation, "pathname" | "search">): boolean {
  return onFleetPage(router, location.pathname) && fleetSearch(location.search).panel === "docs"
}

/** Whether the shown fleet page has the Docs panel open beside it. */
export function useFleetDocs(): boolean {
  const router = useRouter()
  return useRouterState({ select: (state) => fleetDocsAt(router, state.location) })
}

/** Closes the Docs panel beside a fleet page, which stays where it is. */
export function useCloseFleetDocs(): () => void {
  const router = useRouter()
  return () => void router.navigate({ to: ".", search: ({ panel: _, ...kept }) => kept })
}

/** `location`, or on a fleet page the workspace address it was left at. */
function workspaceAt(router: AppRouter, location: ParsedLocation): Pick<ParsedLocation, "pathname" | "search" | "href"> {
  if (!onFleetPage(router, location.pathname)) return location
  return workspaceLocations.get(router) ?? { pathname: HOME, search: {}, href: HOME }
}

/** The session the address names, a link from before ids had prefixes
 * included. A fleet page names the session the workspace behind it shows. */
export function routedSession(router: AppRouter): string | null {
  return sessionAt(router, workspaceAt(router, router.latestLocation).pathname)
}

function sessionAt(router: AppRouter, pathname: string): string | null {
  const match = router.matchRoutes(pathname).find((match) => match.routeId === sessionRoute.id)
  return match ? currentSessionId((match.params as { sessionId: string }).sessionId) : null
}

function showSession(router: AppRouter, storage: TokenStorage, sessionId: string, replace: boolean, node?: NodeId) {
  const search = { panel: readLayout(storage, sessionId).panel, sessionNode: node === SELF_NODE ? undefined : node }
  void router.navigate({ to: "/sessions/$sessionId", params: { sessionId }, search, replace })
}

export function routerSessionRoute(router: AppRouter, storage: TokenStorage): SessionRoute {
  return {
    read: () => routedSession(router),
    readNode: () => nodeIdSchema.safeParse(panelSearch(workspaceAt(router, router.latestLocation).search).sessionNode).data,
    write: (sessionId, takesOver = false, node, asked = false) => {
      const routed = routedSession(router)
      const { pathname, search } = router.latestLocation
      const covered = onFleetPage(router, pathname)
      if (routed === sessionId && !(asked && covered)) {
        const sessionNode = node === SELF_NODE ? undefined : node
        if (node !== undefined && !covered && panelSearch(search).sessionNode !== sessionNode) {
          void router.navigate({ to: ".", search: (previous) => ({ ...previous, sessionNode }), replace: true })
        }
        return
      }
      showSession(router, storage, sessionId, takesOver && routed === null && !covered, node)
    },
  }
}

/** Shows the workspace as a fleet page left it. */
export function useLeaveFleet(): () => void {
  const router = useRouter()
  return () => {
    if (onFleetPage(router, router.latestLocation.pathname)) router.history.push(workspaceAt(router, router.latestLocation).href)
  }
}

/** Whether the page shows a fleet page rather than the workspace. */
export function useOnFleetPage(): boolean {
  const router = useRouter()
  return useRouterState({ select: (state) => onFleetPage(router, state.location.pathname) })
}

/** Whether a page of a space shows in place of the chat, with the sidebar beside it. */
export function useSpacePageShown(): boolean {
  const router = useRouter()
  return useRouterState({ select: (state) => matches(router, state.location.pathname, [spacePageRoute]) })
}

/** Whether a fleet page shows in place of the workspace: at its address, unless the page is
 * signed out, whose workspace then asks to sign in. */
export function useFleetShown(): boolean {
  const router = useRouter()
  const address = useRouterState({ select: (state) => matches(router, state.location.pathname, FULL_PAGES) })
  const signedIn = useApp((state) => state.connection === "connecting" || isSignedIn(state))
  return address && signedIn
}

/** The node a node page's address names, as written there. */
export function useNodeParam(): string | undefined {
  return useRouterState({ select: (state) => (state.matches.find((match) => match.routeId === nodeRoute.id)?.params as { node?: string } | undefined)?.node })
}

/** The app an app's page names, as written there. */
export function useAppParam(): string | undefined {
  return useRouterState({ select: (state) => (state.matches.find((match) => match.routeId === appRoute.id)?.params as { name?: string } | undefined)?.name })
}

/** The section of a node's pages the address shows, overview when none. */
export function useNodeSection(): NodeSection {
  return useRouterState({ select: (state) => NODE_SECTIONS.find((section) => state.location.pathname.split("/")[NODE_SECTION_SEGMENT] === section) ?? "overview" })
}

/** The settings section a node's settings address names, undefined when it names none. */
export function useSettingsSection(): string | undefined {
  return useRouterState({ select: (state) => (state.matches.find((match) => match.routeId === nodeSettingsSectionRoute.id)?.params as { section?: string } | undefined)?.section })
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

/** Resumes the session the workspace shows once its address changes. A fleet page leaves it as it was. */
export function syncSessionRoute(router: AppRouter, store: AppStore) {
  let previous = workspaceAt(router, router.latestLocation).pathname
  return router.subscribe("onResolved", () => {
    const pathname = workspaceAt(router, router.latestLocation).pathname
    if (pathname === previous) return
    previous = pathname
    if (store.getState().connection === "online") store.getState().resume()
  })
}

/** Opens a session's chat, in the panel it last showed, leaving a fleet page even for the session the workspace
 * behind it shows. */
export function useOpenSession(): (sessionId: string) => void {
  const router = useRouter()
  return (sessionId) => routerSessionRoute(router, localStorage).write(sessionId, false, undefined, true)
}

/** Shows the home route in the panel the workspace shows, leaving any open session. */
function leaveSession(router: AppRouter, storage: TokenStorage) {
  const sessionId = routedSession(router)
  if (sessionId === null) return
  const panel = panelSearch(workspaceAt(router, router.latestLocation).search).panel ?? readLayout(storage, sessionId).panel
  void router.navigate({ to: "/", search: { panel } })
}

export function useLeaveSession(): () => void {
  const router = useRouter()
  return () => leaveSession(router, localStorage)
}

/** Puts the address on `session`, the chat focused last, or on Home for none. A fleet page keeps
 * its address and answers false. On the page's `first` call, an address naming a session wins. */
export function followFocusedChat(router: AppRouter, storage: TokenStorage, session: string | null, first: boolean, node?: NodeId): boolean {
  if (onFleetPage(router, router.latestLocation.pathname)) return false
  if (first && routedSession(router) !== null) return true
  if (session === null) leaveSession(router, storage)
  else routerSessionRoute(router, storage).write(session, false, node)
  return true
}

/** The panel search `location` shows. A fleet page shows the Docs panel open beside it, or else the workspace's panel
 * with the docs place the page keeps, so a Docs panel closing there finds its place in the link and does not reopen. */
function shownPanelSearch(router: AppRouter, location: ParsedLocation): PanelSearch {
  const workspace = panelSearch(workspaceAt(router, location).search)
  if (!onFleetPage(router, location.pathname)) return workspace
  const fleet = fleetSearch(location.search)
  if (fleet.panel === "docs") return fleet
  return fleet.doc === undefined && fleet.section === undefined ? workspace : { ...workspace, doc: fleet.doc, section: fleet.section }
}

/** The workspace's panel, which a fleet page leaves as it was, or the Docs panel open beside a fleet page. */
export function usePanel() {
  const router = useRouter()
  const search = useRouterState({ select: (state) => shownPanelSearch(router, state.location), structuralSharing: true })
  const pathname = useRouterState({ select: (state) => workspaceAt(router, state.location).pathname })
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

/** The page's place in its history, which going back or forward changes, as each push writes the
 * next, and a replace keeps. A subscriber to the history instead would stop a router outside
 * `RouterProvider`, as in tests, from loading what it navigates to. */
export function useHistoryEntry(): number {
  return useRouterState({ select: (state) => state.location.state.__TSR_index })
}

/** The page's whole address, which every navigation to somewhere else changes. */
export function useAddress(): string {
  return useRouterState({ select: (state) => state.location.href })
}

/** Changes `details` in the workspace's address in place, from a component that may render outside
 * the router, as in its own tests, where it changes nothing. A fleet page keeps its address. */
export function useReplaceSearch(): (details: Omit<PanelSearch, "panel">) => void {
  const router = useRouter({ warn: false }) as AppRouter | undefined
  return (details) => {
    if (router && !onFleetPage(router, router.latestLocation.pathname)) void router.navigate({ to: ".", search: (previous) => ({ ...previous, ...details }), replace: true })
  }
}

/** The workspace's address with `details` changed, for another window to open, or null from a
 * component rendered outside the router. */
export function useSearchHref(): (details: Omit<PanelSearch, "panel">) => string | null {
  const router = useRouter({ warn: false }) as AppRouter | undefined
  return (details) => (router ? router.history.createHref(router.buildLocation({ to: ".", search: (previous) => ({ ...previous, ...details }) }).href) : null)
}

/** Shows `panel` for the address the router is at when called, so a
 * `setPanel` made before a navigation stays the same function after it.
 * From a fleet page the Docs panel opens beside the page, and any other panel goes back to the
 * workspace, keeping the page in the history. */
function showPanel(router: AppRouter, panel: PanelSelection, details: Omit<PanelSearch, "panel">) {
  const shown = router.latestLocation
  if (panel === "docs" && onFleetPage(router, shown.pathname)) {
    void router.navigate({ to: ".", search: (kept) => ({ ...kept, ...fleetSearch({ ...details, panel }) }), replace: fleetDocsAt(router, shown) })
    return
  }
  const sessionId = routedSession(router)
  saveLayout(localStorage, sessionId, { panel })
  const search = { ...panelSearch(workspaceAt(router, shown).search), ...details, panel }
  const replace = !onFleetPage(router, shown.pathname)
  if (sessionId === null) {
    void router.navigate({ to: "/", search, replace })
  } else {
    void router.navigate({ to: "/sessions/$sessionId", params: { sessionId }, search, replace })
  }
}
