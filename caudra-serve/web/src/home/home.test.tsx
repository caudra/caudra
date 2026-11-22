import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { HOME_TAB, tabId, type CenterTab, type WorktreeRef } from "@/center/model"
import { TooltipProvider } from "#web/components/ui/tooltip"
import type { OpenTarget } from "@/chat/machine/messages"
import Home, { MACHINES, NEEDS_YOU, RECENT_SESSIONS_LABEL } from "#web/home/home"
import { nodeIdSchema, SELF_NODE } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import type { Project, Worktree } from "@/projects/api"
import { appRouter } from "#web/router"
import { createAppStore, StoreContext, type AppStore } from "@/store"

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

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  mock.restore()
})

async function mountHome(nodes: LinkedNode[] = [], projects: Project[] = [APP], overview = { commits: [COMMIT], cards: [CARD] }): Promise<AppStore> {
  spyOn(globalThis, "fetch").mockImplementation((async (path: RequestInfo | URL) =>
    String(path).includes("/overview") ? Response.json(overview) : Response.json([])) as unknown as typeof globalThis.fetch)
  const store = createAppStore({
    fetch: (async () => Response.json([])) as unknown as typeof globalThis.fetch,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.setState({ nodeListing: { kind: "listed", nodes }, projectTree: projects, refreshProjects: async () => undefined })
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

function click(selector: string) {
  act(() => document.querySelector<HTMLElement>(`${selector} button`)!.click())
}

async function openPlaceMenu(place: Element) {
  const trigger = place.querySelector<HTMLButtonElement>('[data-testid="home-place-menu"]')!
  await act(async () => { trigger.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })) })
  return [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')]
}

test("only Needs you and Recent sessions show an empty state", async () => {
  await mountHome([], [], { commits: [], cards: [] })
  const sections = [...document.querySelectorAll('section[data-testid^="home-"]')]
  expect(sections.map((section) => section.getAttribute("aria-label"))).toEqual([NEEDS_YOU, RECENT_SESSIONS_LABEL])
  for (const section of sections) expect(section.querySelector('[data-testid="home-empty"]')).not.toBeNull()
})

test("a checkout keeps New session inline and opens its graph from the menu", async () => {
  const store = await mountHome()
  const place = document.querySelector('[data-testid="home-place"]')!
  expect(place.querySelector<HTMLButtonElement>('[data-testid="home-place-new-session"]')!.disabled).toBe(false)
  for (const id of PLACE_ACTIONS) expect(document.querySelector(`[data-testid="${id}"]`)).toBeNull()

  const items = await openPlaceMenu(place)
  expect(items.map((item) => item.dataset.testid)).toEqual(PLACE_ACTIONS)
  await act(async () => document.querySelector<HTMLElement>('[data-testid="home-place-graph"]')!.click())
  const { groups, activeGroup } = store.getState().center
  expect(groups[activeGroup]!.tabs).toEqual([HOME_TAB, tabId({ kind: "graph", ...MAIN_REF })])
})

test("offline checkouts disable New session and all menu actions", async () => {
  await mountHome([{ ...REMOTE, online: false }], [{ ...APP, node: NODE, worktrees: [{ ...MAIN, node: NODE }] }])
  const place = document.querySelector('[data-testid="home-place"]')!
  expect(place.querySelector<HTMLButtonElement>('[data-testid="home-place-new-session"]')!.disabled).toBe(true)
  const items = await openPlaceMenu(place)
  expect(items.map((item) => item.dataset.testid)).toEqual(PLACE_ACTIONS)
  for (const item of items) expect(item.getAttribute("aria-disabled")).toBe("true")
})

test("a recent session opens in a tab of its own", async () => {
  const store = await mountHome()
  const open = mock((_session: OpenTarget, _placement?: unknown) => undefined)
  act(() => store.setState({ open }))

  click('[data-testid="home-session"][data-session-id="s1"]')

  expect(open.mock.calls).toEqual([[expect.objectContaining({ id: "s1", cwd: MAIN.root }), "tab"]])
})

test("a board card opens on its board, and a commit in a tab beside Home", async () => {
  const store = await mountHome()
  const openBoardCard = mock((_worktree: WorktreeRef, _card: string) => undefined)
  act(() => store.setState({ openBoardCard }))

  click('[data-testid="home-card"]')
  click('[data-testid="home-commit"]')

  expect(openBoardCard.mock.calls).toEqual([[MAIN_REF, CARD.card]])
  const commit: CenterTab = { kind: "commit", id: COMMIT.id, ...MAIN_REF }
  const { tabs, groups, activeGroup } = store.getState().center
  expect(Object.keys(tabs)).toContain(tabId(commit))
  expect(groups[activeGroup]!.tabs).toEqual([HOME_TAB, tabId(commit)])
})

test("machines show only once another machine is paired", async () => {
  await mountHome()
  expect(document.querySelector('[data-testid="home-machines"]')).toBeNull()
  act(() => mounted.splice(0).forEach((root) => root.unmount()))
  mock.restore()

  await mountHome([REMOTE])

  const section = document.querySelector('[data-testid="home-machines"]')!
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
