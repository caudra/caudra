import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { HOME_TAB, tabId, type CenterTab, type WorktreeRef } from "@/center/model"
import { TooltipProvider } from "#web/components/ui/tooltip"
import type { OpenTarget } from "@/chat/machine/messages"
import Home, { MACHINES } from "#web/home/home"
import { nodeIdSchema, SELF_NODE } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import type { Project, Worktree } from "@/projects/api"
import { appRouter } from "#web/router"
import { createAppStore, StoreContext, type AppStore, type RecentFile } from "@/store"
import type { GitGraph } from "@/workbench/schema"

const NODE = nodeIdSchema.parse("r".repeat(43))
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

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  mock.restore()
  localStorage.clear()
})

async function mountHome(nodes: LinkedNode[] = [], projects: Project[] = [APP], overview = { commits: [COMMIT], cards: [CARD] }, recentFiles: RecentFile[] = []): Promise<AppStore> {
  spyOn(globalThis, "fetch").mockImplementation((async (path: RequestInfo | URL) =>
    String(path).includes("/overview") ? Response.json(overview) : String(path).includes("/git/graph") ? Response.json(GRAPH) : Response.json([])) as unknown as typeof globalThis.fetch)
  const store = createAppStore({
    fetch: (async () => Response.json([])) as unknown as typeof globalThis.fetch,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.setState({ nodeListing: { kind: "listed", nodes }, projectTree: projects, refreshProjects: async () => undefined, recentFiles })
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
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

test("recent files list those in scope, and one opens in a tab beside Home", async () => {
  const store = await mountHome([], [APP], undefined, [PLAN, ELSEWHERE])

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

test("the commit graph reads its commits once unfolded, and a commit opens in a tab beside Home", async () => {
  const store = await mountHome()
  const graphReads = () => (globalThis.fetch as unknown as ReturnType<typeof mock>).mock.calls.filter(([path]) => String(path).includes("/git/graph"))
  expect(graphReads()).toEqual([])

  await unfold("home-commits")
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
  expect(section.querySelector('[data-testid="home-machine"]')!.textContent).toContain(REMOTE.label)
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
