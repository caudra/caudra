import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { APPS_PATH, type AppSummary } from "@/apps/api"
import { APP as APP_NAME, RUN_ID, summary } from "@/apps/fixture"
import { HEALTH, lastRunText, reasonText } from "@/apps/text"
import { HOME_TAB, tabId, type CenterTab, type WorktreeRef } from "@/center/model"
import { TooltipProvider } from "#web/components/ui/tooltip"
import type { OpenTarget } from "@/chat/machine/messages"
import { APPS } from "#web/apps/apps-list"
import { ALL_APPS } from "#web/home/apps"
import Home, { MACHINES } from "#web/home/home"
import { SHOW_ALL } from "#web/home/section"
import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import type { LinkedNode } from "@/nodes/api"
import type { Project, Worktree } from "@/projects/api"
import { appRouter } from "#web/router"
import { createAppStore, StoreContext, type AppStore, type RecentFile } from "@/store"
import type { GitGraph } from "@/workbench/schema"

const NODE = testNodeId("node")
const SEEN = Date.UTC(2026, 9, 30, 12)
const MAIN: Worktree = { id: "main", root: "/work/app", branch: "main", main: true, sessions: [{ id: "s1", title: "Fix the login", cwd: "/work/app", updated_at: 100 }] }
const APP: Project = { id: "app", root: "/work/app", name: "app", worktrees: [MAIN], sessions: [] }
const COMMIT = { project: "app", worktree: "main", branch: "main", id: "c1", summary: "Fix the build", author: "Ada", time: 100, origin: null }
const CARD = { project: "app", worktree: "main", repository: "/work/app/.git", card: "card_1", title: "Ship it", lane: "lane_1", lane_name: "Doing", updated: 1_000, sessions: [] }
const REMOTE: LinkedNode = {
  id: NODE,
  label: "build box",
  kind: "remote",
  online: true,
  instances: [],
  sessions: { total: 2, offline: 0 },
  scopes: [],
  created_at: SEEN,
  last_seen: SEEN,
  revoked_at: null,
}
const MAIN_REF: WorktreeRef = { node: SELF_NODE, worktree: "main" }
const PLACE_ACTIONS = ["home-place-board", "home-place-graph", "home-place-terminal"]
const SCOPE_ACTIONS = ["home-scope-board", "home-scope-graph", "home-scope-terminal"]
const LINKED: Worktree = { id: "login", root: "/work/app-login", branch: "login", main: false, sessions: [] }
const GRAPH: GitGraph = {
  origins: {}, next: null, head: "main", shallow: false, upstream: null,
  commits: [{ id: "c1", summary: "Fix the build", author: "Ada", email: "ada@example.invalid", body: null, committed: 1_700_000_000, refs: [], boundary: false, remote_only: false, parents: [] }],
  layout: { rows: [{ id: "c1", kind: "node", column: 0, color: "current", input: [], output: [] }], max_lanes: 1 },
}
const PLAN: RecentFile = { node: SELF_NODE, worktree: "main", path: "docs/plan.md", at: 2 }
const ELSEWHERE: RecentFile = { node: SELF_NODE, worktree: "gone", path: "notes.md", at: 1 }

const FAILED_RUN = { run: RUN_ID, tool: "post", status: "failed", principal: "trigger", started_at: SEEN - 7_200_000, finished_at: SEEN - 7_200_000 } as const
const FAILING = summary({ name: "failing", health: "failing", reasons: [{ kind: "run_failed", run: RUN_ID, tool: "post", status: "failed", error: "script", finished_at: SEEN }], last_run: FAILED_RUN })
const PAUSED = summary({ name: "paused", health: "paused", reasons: [{ kind: "trigger_paused", trigger: "daily", since: SEEN }], paused_triggers: 1 })
const WITH_UI = summary({ name: "triage", ui: true })

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []
let router: ReturnType<typeof appRouter>

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  mock.restore()
  localStorage.clear()
})

async function mountHome(nodes: LinkedNode[] = [], projects: Project[] = [APP], overview = { commits: [COMMIT], cards: [CARD] }, recentFiles: RecentFile[] = [], apps: AppSummary[] = []): Promise<AppStore> {
  spyOn(globalThis, "fetch").mockImplementation((async (path: RequestInfo | URL) =>
    String(path).includes("/overview") ? Response.json(overview) : String(path).includes("/git/graph") ? Response.json(GRAPH) : Response.json([])) as unknown as typeof globalThis.fetch)
  const store = createAppStore({
    fetch: (async (path: RequestInfo | URL) =>
      String(path) !== APPS_PATH ? Response.json([]) : Response.json({ apps })) as unknown as typeof globalThis.fetch,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.setState({ nodeListing: { kind: "listed", nodes }, projectTree: projects, refreshProjects: async () => undefined, recentFiles })
  router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
  await router.load()
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () =>
    root.render(
      <RouterContextProvider router={router}>
        <StoreContext.Provider value={store}>
          <TooltipProvider>
            <Home id={HOME_TAB} shown />
          </TooltipProvider>
        </StoreContext.Provider>
      </RouterContextProvider>
    )
  )
  await act(() => store.getState().refreshApps())
  return store
}

async function unfold(testId: string) {
  const details = document.querySelector<HTMLDetailsElement>(`[data-testid="${testId}"]`)!
  await act(async () => {
    details.open = true
    details.dispatchEvent(new Event("toggle"))
  })
  return details
}

function click(selector: string) {
  act(() => document.querySelector<HTMLElement>(`${selector} button`)!.click())
}

async function openPlaceMenu(place: Element) {
  const trigger = place.querySelector<HTMLButtonElement>('[data-testid="home-place-menu"]')!
  await act(async () => { trigger.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })) })
  return [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')]
}

test("Home with nothing to show yet offers what it makes and folds nothing", async () => {
  await mountHome([], [], { commits: [], cards: [] })

  expect(document.querySelectorAll('section[data-testid^="home-"]:not([data-testid="home-create"]), details[data-testid^="home-"]').length).toBe(0)
  expect(document.querySelector('[data-testid="home-create"]')).not.toBeNull()
})

test("hiding the first-run checklist keeps the starter and survives reopening Home", async () => {
  await mountHome([], [])
  const checklist = '[data-testid="setup-checklist"]'
  act(() => [...document.querySelectorAll<HTMLButtonElement>(`${checklist} button`)].find(button => button.textContent === "Hide")!.click())
  expect(document.querySelector(checklist)).toBeNull()
  expect(document.querySelector('[data-testid="starter-prompt"]')).not.toBeNull()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  await mountHome([], [])
  expect(document.querySelector(checklist)).toBeNull()
})

test("a lone checkout names its branch and opens its board, graph and terminal from the header", async () => {
  const store = await mountHome()

  expect(document.querySelector('[data-testid="home-branch"]')!.textContent).toBe(MAIN.branch!)
  expect(document.querySelector('[data-testid="home-places"]')).toBeNull()
  expect(SCOPE_ACTIONS.map((id) => document.querySelector(`[data-testid="${id}"]`) !== null)).toEqual([true, true, true])
  await act(async () => document.querySelector<HTMLElement>('[data-testid="home-scope-graph"]')!.click())
  const { groups, activeGroup } = store.getState().center
  expect(groups[activeGroup]!.tabs).toEqual([HOME_TAB, tabId({ kind: "graph", ...MAIN_REF })])
})

test("an offline lone checkout disables its header actions", async () => {
  await mountHome([{ ...REMOTE, online: false }], [{ ...APP, node: NODE, worktrees: [{ ...MAIN, node: NODE }] }])

  for (const id of SCOPE_ACTIONS) expect(document.querySelector<HTMLButtonElement>(`[data-testid="${id}"]`)!.disabled).toBe(true)
})

test("places list once there is more than one, each keeping New session inline and the rest in its menu", async () => {
  await mountHome([], [{ ...APP, worktrees: [MAIN, LINKED] }])
  const place = document.querySelector('[data-testid="home-place"]')!
  expect(place.querySelector<HTMLButtonElement>('[data-testid="home-place-new-session"]')!.disabled).toBe(false)
  expect(document.querySelector('[data-testid="home-branch"]')).toBeNull()

  const items = await openPlaceMenu(place)
  expect(items.map((item) => item.dataset.testid)).toEqual(PLACE_ACTIONS)
})

test("the newest session is the one to resume, and opens in a tab of its own", async () => {
  const store = await mountHome()
  const open = mock((_session: OpenTarget, _placement?: unknown) => undefined)
  act(() => store.setState({ open }))

  click('[data-testid="home-resume"] [data-testid="home-session"][data-session-id="s1"]')

  expect(open.mock.calls).toEqual([[expect.objectContaining({ id: "s1", cwd: MAIN.root }), "tab"]])
})

test("running sessions list without unfolding, and Resume shows the newest three until asked for all", async () => {
  const sessions = ["s1", "s2", "s3", "s4", "s5"].map((id, index) => ({ id, title: id, cwd: MAIN.root, updated_at: 100 + index }))
  const store = await mountHome([], [{ ...APP, worktrees: [{ ...MAIN, sessions }] }])
  act(() => store.setState({ statuses: { s5: { session: "s5", state: "working", subagents: [], more: 0, holder: "server" } } }))
  const ids = (testId: string) => [...document.querySelectorAll<HTMLElement>(`[data-testid="${testId}"] [data-testid="home-session"]`)].map((row) => row.dataset.sessionId)

  expect(ids("home-working")).toEqual(["s5"])
  expect(ids("home-resume")).toEqual(["s4", "s3", "s2"])
  act(() => [...document.querySelectorAll<HTMLButtonElement>('[data-testid="home-resume"] button')].find((button) => button.textContent === SHOW_ALL)!.click())
  expect(ids("home-resume")).toEqual(["s4", "s3", "s2", "s1"])
})

test("recent files fold to those in scope, and one opens in a tab beside Home", async () => {
  const store = await mountHome([], [APP], undefined, [PLAN, ELSEWHERE])
  expect(document.querySelector('[data-testid="home-files"] [data-testid="home-summary"]')!.textContent).toBe("1 file")

  await unfold("home-files")
  const files = [...document.querySelectorAll<HTMLElement>('[data-testid="home-file"]')]
  expect(files.map((file) => file.dataset.path)).toEqual([PLAN.path])
  click('[data-testid="home-file"]')

  const { groups, activeGroup } = store.getState().center
  expect(groups[activeGroup]!.tabs).toEqual([HOME_TAB, tabId({ kind: "file", ...MAIN_REF, path: PLAN.path })])
})

test("board cards fold to their count and open on their board", async () => {
  const store = await mountHome()
  const openBoardCard = mock((_worktree: WorktreeRef, _card: string) => undefined)
  act(() => store.setState({ openBoardCard }))
  expect(document.querySelector('[data-testid="home-cards"] [data-testid="home-summary"]')!.textContent).toBe("1 card")
  expect(document.querySelector('[data-testid="home-card"]')).toBeNull()

  await unfold("home-cards")
  click('[data-testid="home-card"]')

  expect(openBoardCard.mock.calls).toEqual([[MAIN_REF, CARD.card]])
})

test("a lone checkout shows its commit graph unfolded, and a commit opens in a tab beside Home", async () => {
  const store = await mountHome()
  const graphReads = () => (globalThis.fetch as unknown as ReturnType<typeof mock>).mock.calls.filter(([path]) => String(path).includes("/git/graph"))

  expect(document.querySelector("details[data-testid=\"home-commits\"]")).toBeNull()
  await act(async () => document.querySelector<HTMLElement>('[data-testid="home-commit"]')!.click())

  expect(graphReads()).toHaveLength(1)
  const commit: CenterTab = { kind: "commit", id: COMMIT.id, ...MAIN_REF }
  const { groups, activeGroup } = store.getState().center
  expect(groups[activeGroup]!.tabs).toEqual([HOME_TAB, tabId(commit)])
})

test("a section unfolded stays unfolded on the next visit", async () => {
  await mountHome()
  await unfold("home-cards")
  act(() => mounted.splice(0).forEach((root) => root.unmount()))
  mock.restore()

  await mountHome()

  expect(document.querySelector<HTMLDetailsElement>('[data-testid="home-cards"]')!.open).toBe(true)
  expect(document.querySelector('[data-testid="home-card"]')).not.toBeNull()
})

test("machines show only once another machine is paired", async () => {
  await mountHome()
  expect(document.querySelector('[data-testid="home-machines"]')).toBeNull()
  act(() => mounted.splice(0).forEach((root) => root.unmount()))
  mock.restore()

  await mountHome([REMOTE])

  const section = await unfold("home-machines")
  expect(section.getAttribute("aria-label")).toBe(MACHINES)
  const row = section.querySelector('[data-testid="home-machine"]')!
  expect(row.textContent).toContain(REMOTE.label)
  expect(row.querySelector<SVGElement>('[data-testid="machine-mark"]')!.dataset.machine).toBe("remote")
})

test("an unhealthy app needs the user and opens its page, while one the user paused does not", async () => {
  await mountHome([], [APP], undefined, [], [summary(), PAUSED, FAILING])

  const needs = [...document.querySelectorAll<HTMLElement>('[data-testid="home-needs"] [data-testid="home-app-attention"]')]
  expect(needs.map((row) => row.dataset.app)).toEqual([FAILING.name])
  expect(needs[0]!.textContent).toContain(HEALTH.failing.label)
  expect(needs[0]!.textContent).toContain(reasonText(FAILING.reasons[0]!).title)
  click('[data-testid="home-app-attention"]')

  expect(router.latestLocation.pathname).toBe(`/hub/apps/${FAILING.name}`)
})

test("apps fold to their count, list the least healthy first, and open the app's UI beside Home or else its page", async () => {
  const store = await mountHome([], [APP], undefined, [], [summary(), WITH_UI, FAILING])
  expect(document.querySelector('[data-testid="home-apps"] [data-testid="home-summary"]')!.textContent).toBe("3 apps")
  expect(document.querySelector('[data-testid="home-app"]')).toBeNull()

  const section = await unfold("home-apps")
  const rows = [...section.querySelectorAll<HTMLElement>('[data-testid="home-app"]')]
  expect(section.getAttribute("aria-label")).toBe(APPS)
  expect(rows.map((row) => [row.dataset.app, row.querySelector<HTMLElement>('[data-testid="home-app-health"]')!.dataset.health])).toEqual([
    [FAILING.name, "failing"],
    [APP_NAME, "ok"],
    [WITH_UI.name, "ok"],
  ])
  expect(rows[0]!.textContent).toContain(lastRunText(FAILING))
  click(`[data-testid="home-app"][data-app="${WITH_UI.name}"]`)
  const { groups, activeGroup } = store.getState().center
  expect(groups[activeGroup]!.tabs).toEqual([HOME_TAB, tabId({ kind: "app", app: WITH_UI.name })])

  click(`[data-testid="home-app"][data-app="${APP_NAME}"]`)
  expect(router.latestLocation.pathname).toBe(`/hub/apps/${APP_NAME}`)
})

test("the apps section links to every app", async () => {
  await mountHome([], [APP], undefined, [], [summary()])
  const section = await unfold("home-apps")

  act(() => [...section.querySelectorAll<HTMLButtonElement>("button")].find((button) => button.textContent === ALL_APPS)!.click())

  expect(router.latestLocation.pathname).toBe("/hub/apps")
})


test("Home shows no apps while the server runs none", async () => {
  await mountHome()
  expect(document.querySelector('[data-testid="home-apps"], [data-testid="home-app-attention"]')).toBeNull()
})

test("a worktree a session added indents under the checkout the session works in, and its chip opens the session", async () => {
  const maker = { session: "s1", title: "Fix the login", cwd: MAIN.root, added_in: MAIN.root }
  const linked = (id: string, cwd: string): Worktree => ({ id, root: `/work/app-${id}`, branch: id, main: false, sessions: [], origin: { ...maker, cwd, added_in: cwd } })
  const store = await mountHome([], [{ ...APP, worktrees: [MAIN, linked("split", MAIN.root), linked("fix", "/work/app-split")] }])
  const open = mock((_session: OpenTarget, _placement?: unknown) => undefined)
  act(() => store.setState({ open }))
  const places = [...document.querySelectorAll<HTMLElement>('[data-testid="home-place"]')]

  expect(places.map((place) => [place.dataset.root, place.dataset.depth, place.querySelector('[data-testid="home-place-origin"]') !== null])).toEqual([
    [MAIN.root, "0", false],
    ["/work/app-split", "0", true],
    ["/work/app-fix", "1", true],
  ])
  act(() => places[2]!.querySelector<HTMLElement>('[data-testid="home-place-origin"]')!.click())
  expect(open.mock.calls).toEqual([[{ id: maker.session, title: maker.title, cwd: "/work/app-split" }, "tab"]])
})
