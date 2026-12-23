import { expect, test } from "bun:test"

import { TEST_PAGE } from "@/test/page"
import { CENTER_LAYOUT_KEY, CENTER_LAYOUTS_KEY, chatTab, chatTabId, DEFAULT_LAYOUT, HOME, HOME_TAB, focusedSession, groupOrder, tabId, worktreeKey, type CenterTab } from "@/center/model"
import { nodeIdSchema, nodePrefix, SELF_NODE } from "@/lib/node"
import type { Project } from "@/projects/api"
import { createAppStore, terminalTab, type TokenStorage } from "@/store"
import { CAUDRA_MOUNTS_KEY, LOOSE_WORKTREES_KEY } from "@/store/center"
import { GROUP_KEY } from "@/store/sessions"
import type { OpenTarget } from "@/terminal/open"
import { UNTITLED_KEY } from "@/workbench/untitled"
import { caudraKind, findWorktree } from "#web/workbench/use-worktree"

const TERMINAL = terminalTab(4, SELF_NODE)
const PAGE: CenterTab = { kind: "browser", node: SELF_NODE, project: "app", page: "page-1" }
const SESSION = "s1"
const WORKTREE = { node: SELF_NODE, worktree: "main" }
const FILE = "src/app.ts"
const LOOSE = "loose-1"
const OTHER_LOOSE = "loose-2"
const ROOT = "/elsewhere"
const PLANS = "caudra.plans.main"
const PLANS_ROOT = "/state/projects/app/plans"
const SCRATCH = "caudra.scratch.main"
const SCRATCH_ROOT = "/tmp/caudra/app"
const LINE = 3
const COLUMN = 5
const UNTITLED_TEXT = "draft"
const INCOGNITO_TEXT = "incognito-question-7d1f"

function target(worktree: string, loose: boolean): OpenTarget {
  return { worktree, root: ROOT, branch: null, loose, path: FILE, line: LINE, column: COLUMN }
}

function memoryStorage(): TokenStorage & { items: Map<string, string> } {
  const items = new Map<string, string>()
  return {
    items,
    getItem: (key) => items.get(key) ?? null,
    setItem: (key, value) => void items.set(key, value),
    removeItem: (key) => void items.delete(key),
  }
}

const refusingStorage: TokenStorage = {
  getItem: () => {
    throw new Error("storage is off")
  },
  setItem: () => {
    throw new Error("storage is full")
  },
  removeItem: () => undefined,
}

function store(storage: TokenStorage, tabStorage: TokenStorage = storage) {
  return createAppStore({
    page: TEST_PAGE,
    fetch: async () => Response.json([]),
    storage,
    tabStorage,
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
}

test("a pinned tab comes back pinned in the next page, and unpins there", () => {
  const storage = memoryStorage()
  const first = store(storage)
  first.getState().openCenterTab(TERMINAL)
  first.getState().pinCenterTab(tabId(TERMINAL))

  const second = store(storage)
  expect(second.getState().center.groups.main).toMatchObject({ tabs: [HOME_TAB, tabId(TERMINAL)], pinned: 2 })
  second.getState().unpinCenterTab(tabId(TERMINAL))
  expect(store(storage).getState().center.groups.main!.pinned).toBe(1)
})

test("chats side by side come back in the next page, the one focused last still focused", () => {
  const storage = memoryStorage()
  const first = store(storage)
  first.getState().placeChat(chatTab("a", SELF_NODE), "retarget")
  first.getState().placeChat(chatTab("b", SELF_NODE), { split: "right", beside: "main" })
  first.getState().focusCenterTab(chatTabId("a"))

  const second = store(storage).getState().center
  expect(groupOrder(second.root).map((group) => second.groups[group]!.tabs)).toEqual([[HOME_TAB, chatTabId("a")], [chatTabId("b")]])
  expect(focusedSession(second)).toBe("a")
})

test("a split layout comes back in the next page this browser opens", () => {
  const storage = memoryStorage()
  const first = store(storage)
  first.getState().openCenterTab(TERMINAL)
  first.getState().splitCenterTab(tabId(TERMINAL), "main", "right")

  const second = store(storage).getState().center

  expect(second).toEqual(first.getState().center)
  expect(groupOrder(second.root)).toHaveLength(2)
})

test("the session a browser tab adds to comes back in the next page", () => {
  const storage = memoryStorage()
  const first = store(storage)
  first.getState().openCenterTab(PAGE)
  first.getState().setBrowserTarget(tabId(PAGE), SESSION)

  expect(store(storage).getState().center.tabs[tabId(PAGE)]).toEqual({ ...PAGE, target: SESSION })
})

test("opening a file at a line scrolls there again each time, and opening it plainly does not", () => {
  const center = store(memoryStorage())
  const id = tabId({ kind: "file", ...WORKTREE, path: FILE })

  center.getState().openFile(WORKTREE, FILE, { line: 12 })
  center.getState().openFile(WORKTREE, FILE, { line: 12 })
  expect(center.getState().reveal[id]).toEqual({ line: 12, nonce: 2 })

  center.getState().openFile(WORKTREE, FILE)
  expect(center.getState().reveal[id]).toEqual({ line: 12, nonce: 2 })
})

test("a file preview scrolls to a fragment again each time it is asked to", () => {
  const center = store(memoryStorage())
  const id = tabId({ kind: "file", ...WORKTREE, path: FILE })

  center.getState().revealFragment(id, "install")
  center.getState().revealFragment(id, "install")

  expect(center.getState().previewFragment[id]).toEqual({ fragment: "install", nonce: 2 })
})

test("a file a terminal asks for opens kept and shown beside it, at its line and column", () => {
  const center = store(memoryStorage())
  center.getState().openCenterTab(TERMINAL, { focus: true })
  center.getState().splitCenterTab(tabId(TERMINAL), "main", "right")
  const id = tabId({ kind: "file", ...WORKTREE, path: FILE })

  center.getState().openFromTerminal(tabId(TERMINAL), SELF_NODE, target(WORKTREE.worktree, false))

  const { groups, activeGroup } = center.getState().center
  expect(activeGroup).toBe("main")
  expect(groups.main!.active).toBe(id)
  expect(groups.main!.preview).toBeUndefined()
  expect(center.getState().reveal[id]).toEqual({ line: LINE, column: COLUMN, nonce: 1 })
  expect(center.getState().looseWorktrees).toEqual({})
})

test("a folder outside every project comes back in the next page, while a tab shows a file in it", () => {
  const storage = memoryStorage()
  const first = store(storage)
  first.getState().openFromTerminal(tabId(TERMINAL), SELF_NODE, target(LOOSE, true))
  const loose = { node: SELF_NODE, worktree: LOOSE }

  const second = store(storage)
  second.getState().dropCenterTab(tabId({ kind: "file", ...loose, path: FILE }))
  second.getState().openFromTerminal(tabId(TERMINAL), SELF_NODE, target(OTHER_LOOSE, true))

  expect(first.getState().looseWorktrees[worktreeKey(loose)]).toMatchObject({ id: LOOSE, root: ROOT, node: SELF_NODE })
  expect(Object.keys(second.getState().looseWorktrees)).toEqual([worktreeKey({ node: SELF_NODE, worktree: OTHER_LOOSE })])
})

test("a Caudra directory a tab shows comes back in the next page, and one nothing shows goes with the next listing", () => {
  const storage = memoryStorage()
  const first = store(storage)
  first.getState().setCaudraMounts(WORKTREE, [
    { kind: "plans", id: PLANS, root: PLANS_ROOT },
    { kind: "scratch", id: SCRATCH, root: SCRATCH_ROOT },
  ])
  const plans = { node: SELF_NODE, worktree: PLANS }
  first.getState().openFile(plans, FILE, { keep: true })

  const second = store(storage)
  expect(findWorktree(second.getState(), plans)).toMatchObject({ id: PLANS, root: PLANS_ROOT, kind: "plans" })
  expect(caudraKind(second.getState(), plans)).toBe("plans")
  second.getState().setCaudraMounts(WORKTREE, [])

  expect(Object.keys(store(storage).getState().caudraMounts)).toEqual([worktreeKey(plans)])
})

test("what a page kept under a machine's key fingerprint comes back under its node id", () => {
  const fingerprint = "aLRxlCJBsQD_nG7nv3s6O5meCw9QWEyLt6OaKRAMFo0"
  const remote = nodeIdSchema.parse(fingerprint)
  const loose = { node: remote, worktree: LOOSE }
  const plans = { node: remote, worktree: PLANS }
  const sessions = `${nodePrefix(remote)}/worktrees/app/sessions`
  const legacy = (saved: string) => saved.replaceAll(remote, fingerprint)
  const storage = memoryStorage()
  storage.setItem(LOOSE_WORKTREES_KEY, legacy(JSON.stringify({ [worktreeKey(loose)]: { id: LOOSE, root: ROOT, branch: null, node: remote } })))
  storage.setItem(CAUDRA_MOUNTS_KEY, legacy(JSON.stringify({ [worktreeKey(plans)]: { id: PLANS, root: PLANS_ROOT, kind: "plans", node: remote } })))
  storage.setItem(GROUP_KEY, legacy(JSON.stringify({ root: ROOT, sessions, node: remote })))

  const page = store(storage).getState()

  expect(page.looseWorktrees[worktreeKey(loose)]).toMatchObject({ id: LOOSE, root: ROOT, node: remote })
  expect(caudraKind(page, plans)).toBe("plans")
  expect(page.group).toEqual({ root: ROOT, sessions, node: remote })
})

test("a preview comes back in the next page, and a kept file or diff is no preview", () => {
  const storage = memoryStorage()
  const first = store(storage)
  first.getState().openFile(WORKTREE, FILE)
  first.getState().openDiff(WORKTREE, FILE, "staged", { keep: true })

  const second = store(storage).getState().center

  expect(second.groups.main!.preview).toBe(tabId({ kind: "file", ...WORKTREE, path: FILE }))
  expect(second.groups.main!.active).toBe(tabId({ kind: "diff", ...WORKTREE, path: FILE, target: "staged" }))
})

test("storage that refuses leaves the layout working for this page", () => {
  const center = store(refusingStorage)

  center.getState().openCenterTab(TERMINAL, { focus: true })

  expect(center.getState().center.groups.main!.tabs).toEqual([HOME_TAB, tabId(TERMINAL)])
})

test("an action that changes nothing writes nothing", () => {
  const storage = memoryStorage()
  const center = store(storage)

  center.getState().focusCenterTab(HOME_TAB)
  center.getState().dropCenterTab(HOME_TAB)

  expect(storage.items.has(CENTER_LAYOUTS_KEY)).toBe(false)
  expect(center.getState().center).toBe(DEFAULT_LAYOUT)
})

const APP = { root: "/work/app", sessions: "/api/n/self/worktrees/app/sessions" }
const SITE = { root: "/work/site", sessions: "/api/n/self/worktrees/site/sessions" }
const tabsOf = (page: ReturnType<typeof store>) => Object.keys(page.getState().center.tabs)

test("each scope keeps its own tabs, splits and focus, and one never shown starts with Home", () => {
  const page = store(memoryStorage())
  page.getState().openCenterTab(TERMINAL)
  page.getState().splitCenterTab(tabId(TERMINAL), "main", "right")
  const everyProject = page.getState().center

  page.getState().pickProject(APP)
  const fresh = Object.values(page.getState().center.tabs)
  page.getState().openCenterTab(PAGE, { focus: true })
  page.getState().pickProject(SITE)
  page.getState().pickProject(null)
  const back = page.getState().center
  page.getState().pickProject(APP)

  expect(fresh).toEqual([HOME])
  expect(back).toEqual(everyProject)
  expect(tabsOf(page)).toContain(tabId(PAGE))
  expect(page.getState().center.groups.main!.active).toBe(tabId(PAGE))
})

test("two pages on different scopes keep their own tabs", () => {
  const storage = memoryStorage()
  const [firstTab, secondTab] = [memoryStorage(), memoryStorage()]
  const first = store(storage, firstTab)
  const second = store(storage, secondTab)
  first.getState().pickProject(APP)
  first.getState().openCenterTab(TERMINAL)
  second.getState().pickProject(null)
  second.getState().openCenterTab(PAGE)

  expect(tabsOf(store(storage, firstTab))).toContain(tabId(TERMINAL))
  expect(tabsOf(store(storage, firstTab))).not.toContain(tabId(PAGE))
  expect(tabsOf(store(storage, secondTab))).toEqual([HOME_TAB, tabId(PAGE)])
})

test("the one layout an earlier version kept becomes the picked scope's", () => {
  const storage = memoryStorage()
  const tabStorage = memoryStorage()
  storage.setItem(CENTER_LAYOUT_KEY, JSON.stringify({ ...DEFAULT_LAYOUT, tabs: { ...DEFAULT_LAYOUT.tabs, [tabId(TERMINAL)]: TERMINAL }, groups: { main: { ...DEFAULT_LAYOUT.groups.main!, tabs: [HOME_TAB, tabId(TERMINAL)] } } }))
  tabStorage.setItem(GROUP_KEY, JSON.stringify(APP))

  const page = store(storage, tabStorage)
  const upgraded = tabsOf(page)
  page.getState().pickProject(null)

  expect(upgraded).toEqual([HOME_TAB, tabId(TERMINAL)])
  expect(storage.items.has(CENTER_LAYOUT_KEY)).toBe(false)
  expect(tabsOf(page)).toEqual([HOME_TAB])
})

test("a scope its machine no longer lists loses its tabs, and every project's keep theirs", () => {
  const page = store(memoryStorage())
  page.getState().openCenterTab(PAGE)
  page.getState().pickProject(APP)
  page.getState().openCenterTab(TERMINAL)
  page.getState().pickProject(null)

  page.getState().hearProjects(SELF_NODE, [])
  const everyProject = tabsOf(page)
  page.getState().pickProject(APP)

  expect(everyProject).toEqual([HOME_TAB, tabId(PAGE)])
  expect(tabsOf(page)).not.toContain(tabId(TERMINAL))
})

const REPOSITORY: Project = {
  id: "work",
  root: "/work",
  name: "work",
  sessions: [],
  worktrees: [
    { id: "main", root: "/work", branch: "main", main: true, sessions: [] },
    { id: "app", root: APP.root, branch: "app", main: false, sessions: [] },
    { id: "site", root: SITE.root, branch: "site", main: false, sessions: [] },
  ],
}
const SITE_TERMINAL = { kind: "terminal", id: 9, node: SELF_NODE } as const
const NODE_TERMINAL = { ...TERMINAL, node: SELF_NODE }
const focusedTab = (page: ReturnType<typeof store>) => {
  const { center } = page.getState()
  return center.groups[center.activeGroup]!.active
}
const scopeOf = (page: ReturnType<typeof store>) => page.getState().group?.sessions ?? null

function listed() {
  const page = store(memoryStorage())
  page.getState().hearProjects(SELF_NODE, [REPOSITORY])
  return page
}

test("hearing the same projects again keeps them, and a new checkout keeps the unchanged ones", () => {
  const page = listed()
  const first = page.getState().projectTree!

  page.getState().hearProjects(SELF_NODE, structuredClone([REPOSITORY]))
  expect(page.getState().projectTree).toBe(first)

  const added = { id: "docs", root: "/work-docs", branch: "docs", main: false, sessions: [] }
  page.getState().hearProjects(SELF_NODE, [{ ...structuredClone(REPOSITORY), worktrees: [...structuredClone(REPOSITORY.worktrees!), added] }])
  const [kept] = page.getState().projectTree!
  expect(kept).not.toBe(first[0])
  expect(kept!.worktrees![0]).toBe(first[0]!.worktrees![0])
})

test("revealing a tab the shown layout holds focuses it there", () => {
  const page = listed()
  page.getState().pickProject(APP)
  page.getState().openCenterTab(TERMINAL)
  page.getState().focusCenterTab(HOME_TAB)

  page.getState().revealCenterTab(NODE_TERMINAL, SITE.root)

  expect(scopeOf(page)).toBe(APP.sessions)
  expect(focusedTab(page)).toBe(tabId(TERMINAL))
})

test("revealing a tab a layout put aside holds shows that layout's scope, the one shown last of several", () => {
  const page = listed()
  page.getState().pickProject(SITE)
  page.getState().openCenterTab(TERMINAL)
  page.getState().pickProject(APP)
  page.getState().openCenterTab(TERMINAL)
  page.getState().pickProject(null)

  page.getState().revealCenterTab(NODE_TERMINAL)

  expect(scopeOf(page)).toBe(APP.sessions)
  expect(focusedTab(page)).toBe(tabId(TERMINAL))
})

test("revealing a tab no layout holds picks the row that holds its directory and opens it there", () => {
  const page = listed()
  page.getState().pickProject(APP)

  page.getState().revealCenterTab(SITE_TERMINAL, `${SITE.root}/src`)

  expect(scopeOf(page)).toBe(SITE.sessions)
  expect(focusedTab(page)).toBe(tabId(SITE_TERMINAL))
})

test("revealing a tab no layout holds while every project shows opens it in place", () => {
  const page = listed()

  page.getState().revealCenterTab(SITE_TERMINAL, SITE.root)

  expect(scopeOf(page)).toBeNull()
  expect(focusedTab(page)).toBe(tabId(SITE_TERMINAL))
})

test("an untitled file's text outlives a reload and leaves with its tab", () => {
  const storage = memoryStorage()
  const first = store(storage)
  first.getState().openUntitled()
  const [opened] = Object.values(first.getState().center.tabs).flatMap((tab) => (tab.kind === "untitled" ? [tab] : []))
  expect(opened).toMatchObject({ number: 1 })
  first.getState().untitled.set(opened!.nonce, UNTITLED_TEXT)
  first.getState().untitled.flush()

  const second = store(storage)
  expect(second.getState().untitled.text(opened!.nonce)).toBe(UNTITLED_TEXT)
  second.getState().dropCenterTab(tabId(opened!))

  expect(second.getState().untitled.text(opened!.nonce)).toBe("")
  expect(storage.items.has(UNTITLED_KEY)).toBe(false)
})

function openIncognito(page: ReturnType<typeof store>): Extract<CenterTab, { kind: "incognito" }> {
  const tab = { kind: "incognito", id: page.getState().incognito.start({ node: SELF_NODE, cwd: APP.root, text: INCOGNITO_TEXT, sends: false }) } as const
  page.getState().openCenterTab(tab, { focus: true })
  return tab
}

test("an incognito chat comes back with its scope while the page lives, but no stored layout or later page holds it", () => {
  const storage = memoryStorage()
  const page = store(storage)
  const tab = openIncognito(page)

  page.getState().pickProject(APP)
  const elsewhere = tabsOf(page)
  page.getState().pickProject(null)

  expect(elsewhere).not.toContain(tabId(tab))
  expect(focusedTab(page)).toBe(tabId(tab))
  expect(storage.items.get(CENTER_LAYOUTS_KEY)).not.toContain(tabId(tab))
  expect([...storage.items.values()].join()).not.toContain(INCOGNITO_TEXT)
  expect(tabsOf(store(storage))).toEqual([HOME_TAB])
})

test.each([true, false])("an incognito chat closed in another scope does not come back, with storage available: %s", (available) => {
  const storage = memoryStorage()
  if (!available) storage.setItem = (key, value) => {
    if (key !== CENTER_LAYOUTS_KEY) storage.items.set(key, value)
  }
  const page = store(storage)
  const tab = openIncognito(page)
  page.getState().pickProject(APP)

  page.getState().incognito.close(tab.id)
  page.getState().pickProject(null)

  expect(tabsOf(page)).toEqual([HOME_TAB])
})

test("the tabs of a moved folder's files follow them in every scope, where they stand and as they showed them", () => {
  const page = store(memoryStorage())
  const file = (path: string, worktree = WORKTREE): CenterTab => ({ kind: "file", ...worktree, path })
  const elsewhere = file("src/app.ts", { ...WORKTREE, worktree: "other" })
  const state = page.getState()
  state.openCenterTab(file("src/kept.ts"))
  state.pickProject(APP)
  for (const tab of [file("src/app.ts"), file("src2/app.ts"), elsewhere, file("lib/src/app.ts")]) state.openCenterTab(tab, { focus: true })
  state.focusCenterTab(tabId(file("src/app.ts")))
  state.setTextView(tabId(file("src/app.ts")), "source")

  state.moveFileTabs(WORKTREE, "src", "lib/src")

  const moved = tabId(file("lib/src/app.ts"))
  expect(tabsOf(page).toSorted()).toEqual([HOME_TAB, moved, tabId(file("src2/app.ts")), tabId(elsewhere)].toSorted())
  expect(focusedTab(page)).toBe(moved)
  expect(page.getState().textView).toEqual({ [moved]: "source" })
  state.pickProject(null)
  expect(tabsOf(page)).toEqual([HOME_TAB, tabId(file("lib/src/kept.ts"))])
})
