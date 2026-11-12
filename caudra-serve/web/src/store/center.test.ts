import { expect, test } from "bun:test"

import { CENTER_LAYOUT_KEY, chatTab, chatTabId, DEFAULT_LAYOUT, FIRST_CHAT_TAB, focusedSession, groupOrder, tabId, worktreeKey, type CenterTab } from "@/center/model"
import { SELF_NODE } from "@/lib/node"
import { createAppStore, terminalTab, type TokenStorage } from "@/store"
import type { OpenTarget } from "@/terminal/open"
import { caudraKind, findWorktree } from "@/workbench/use-worktree"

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

function store(storage: TokenStorage) {
  return createAppStore({
    fetch: async () => Response.json([]),
    storage,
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
  expect(second.getState().center.groups.main).toMatchObject({ tabs: [tabId(TERMINAL), FIRST_CHAT_TAB], pinned: 1 })
  second.getState().unpinCenterTab(tabId(TERMINAL))
  expect(store(storage).getState().center.groups.main!.pinned).toBeUndefined()
})

test("chats side by side come back in the next page, the one focused last still focused", () => {
  const storage = memoryStorage()
  const first = store(storage)
  first.getState().placeChat(chatTab("a", SELF_NODE), "retarget")
  first.getState().placeChat(chatTab("b", SELF_NODE), { split: "right", beside: "main" })
  first.getState().focusCenterTab(chatTabId("a"))

  const second = store(storage).getState().center
  expect(groupOrder(second.root).map((group) => second.groups[group]!.tabs)).toEqual([[chatTabId("a")], [chatTabId("b")]])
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

  expect(center.getState().center.groups.main!.tabs).toEqual([FIRST_CHAT_TAB, tabId(TERMINAL)])
})

test("an action that changes nothing writes nothing", () => {
  const storage = memoryStorage()
  const center = store(storage)

  center.getState().focusCenterTab(FIRST_CHAT_TAB)
  center.getState().dropCenterTab(FIRST_CHAT_TAB)

  expect(storage.items.has(CENTER_LAYOUT_KEY)).toBe(false)
  expect(center.getState().center).toBe(DEFAULT_LAYOUT)
})
