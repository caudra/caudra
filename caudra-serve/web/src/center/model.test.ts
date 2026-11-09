import { expect, test } from "bun:test"

import {
  bindTab,
  CHAT_TAB,
  closeTab,
  DEFAULT_LAYOUT,
  flatTabs,
  focusTab,
  groupOf,
  groupOrder,
  MAX_GROUPS,
  moveTab,
  openTab,
  parseLayout,
  reconcileTabs,
  resize,
  splitWith,
  tabId,
  targetTab,
  type CenterLayout,
  type CenterTab,
  type Edge,
} from "@/center/model"
import { SELF_NODE } from "@/lib/node"

const terminal = (id: number): CenterTab => ({ kind: "terminal", id, node: SELF_NODE })
const T1 = tabId(terminal(1))
const T2 = tabId(terminal(2))
const T3 = tabId(terminal(3))
const PAGE: CenterTab = { kind: "browser", node: SELF_NODE, project: "web/app", page: "page-1" }
const NEW_PAGE: CenterTab = { kind: "browser-new", node: SELF_NODE, project: "web/app", nonce: "n1" }

function ids() {
  let next = 0
  return () => `g${++next}`
}

function withTerminals(...numbers: number[]): CenterLayout {
  return numbers.reduce((layout, id) => openTab(layout, terminal(id)), DEFAULT_LAYOUT)
}

function sizesOf(layout: CenterLayout): number[] {
  return layout.root.kind === "split" ? layout.root.sizes : []
}

test("opening a tab places it after the shown tab and focuses it only when asked", () => {
  const background = openTab(DEFAULT_LAYOUT, terminal(1))
  expect(background.groups.main!.tabs).toEqual([CHAT_TAB, T1])
  expect(background.groups.main!.active).toBe(CHAT_TAB)
  const focused = openTab(background, terminal(2), { focus: true })
  expect(focused.groups.main!.tabs).toEqual([CHAT_TAB, T2, T1])
  expect(focused.groups.main!.active).toBe(T2)
  expect(openTab(focused, terminal(2))).toBe(focused)
})

test("closing the shown tab shows the one shown before it", () => {
  const layout = focusTab(focusTab(withTerminals(1, 2, 3), T3), T1)
  const closed = closeTab(layout, T1)
  expect(closed.groups.main!.active).toBe(T3)
  expect(closed.tabs[T1]).toBeUndefined()
})

test("chat never closes", () => {
  expect(closeTab(DEFAULT_LAYOUT, CHAT_TAB)).toBe(DEFAULT_LAYOUT)
})

test.each<[Edge, "horizontal" | "vertical", boolean]>([
  ["left", "horizontal", true],
  ["right", "horizontal", false],
  ["top", "vertical", true],
  ["bottom", "vertical", false],
])("splitting on the %s edge makes a %s split", (edge, orientation, before) => {
  const layout = splitWith(withTerminals(1), T1, "main", edge, ids())
  expect(layout.root).toMatchObject({ kind: "split", orientation, sizes: [50, 50] })
  expect(groupOrder(layout.root)).toEqual(before ? ["g1", "main"] : ["main", "g1"])
  expect(layout.groups.g1).toEqual({ tabs: [T1], active: T1, recent: [T1] })
  expect(layout.activeGroup).toBe("g1")
})

test("a split that runs the same way takes the new group beside its target", () => {
  const newId = ids()
  const twice = splitWith(splitWith(withTerminals(1, 2), T1, "main", "right", newId), T2, "g1", "right", newId)
  expect(groupOrder(twice.root)).toEqual(["main", "g1", "g3"])
  expect(sizesOf(twice)).toEqual([50, 25, 25])
})

test("a split across nests inside its target", () => {
  const newId = ids()
  const layout = splitWith(splitWith(withTerminals(1, 2), T1, "main", "right", newId), T2, "g1", "bottom", newId)
  expect(layout.root).toMatchObject({ kind: "split", orientation: "horizontal", children: [{ id: "main" }, { kind: "split", orientation: "vertical" }] })
})

test("a lone tab cannot split its own group", () => {
  const layout = splitWith(withTerminals(1), T1, "main", "right", ids())
  expect(splitWith(layout, T1, "g1", "left", ids())).toBe(layout)
})

test("splitting stops at the most groups", () => {
  const newId = ids()
  let layout = withTerminals(...Array.from({ length: MAX_GROUPS + 1 }, (_, index) => index + 1))
  for (let id = 1; id <= MAX_GROUPS + 1; id++) layout = splitWith(layout, tabId(terminal(id)), "main", "right", newId)
  expect(Object.keys(layout.groups)).toHaveLength(MAX_GROUPS)
})

test("moving the last tab out of a group removes the group and its split", () => {
  const layout = splitWith(withTerminals(1), T1, "main", "right", ids())
  const moved = moveTab(layout, T1, "main", 0)
  expect(moved.root).toEqual({ kind: "group", id: "main" })
  expect(moved.groups.main!.tabs).toEqual([T1, CHAT_TAB])
  expect(moved.groups.g1).toBeUndefined()
  expect(moved.activeGroup).toBe("main")
})

test("closing the last tab of a nested group joins its siblings into the outer split", () => {
  const newId = ids()
  let layout = splitWith(withTerminals(1, 2, 3), T1, "main", "right", newId)
  layout = splitWith(layout, T2, "g1", "bottom", newId)
  layout = splitWith(layout, T3, "g3", "right", newId)
  const closed = closeTab(closeTab(layout, T1), T2)
  expect(closed.root).toMatchObject({ kind: "split", orientation: "horizontal" })
  expect(groupOrder(closed.root)).toEqual(["main", "g5"])
  expect(sizesOf(closed).reduce((sum, size) => sum + size)).toBeCloseTo(100)
})

test.each([
  [T3, 0, [T3, CHAT_TAB, T1, T2]],
  [CHAT_TAB, 3, [T1, T2, CHAT_TAB, T3]],
  [T1, 4, [CHAT_TAB, T2, T3, T1]],
])("reordering %s to %d", (id, index, order) => {
  const layout = withTerminals(3, 2, 1)
  expect(moveTab(layout, id, "main", index).groups.main!.tabs).toEqual(order)
})

test("resizing keeps sizes that add up to the whole", () => {
  const layout = splitWith(withTerminals(1), T1, "main", "right", ids())
  const split = layout.root.kind === "split" ? layout.root.id : ""
  expect(sizesOf(resize(layout, split, [30, 90]))).toEqual([25, 75])
  expect(resize(layout, split, [100])).toEqual(layout)
})

test("binding a new page keeps its place and focus and drops a copy discovery opened", () => {
  const layout = openTab(openTab(DEFAULT_LAYOUT, PAGE), NEW_PAGE, { focus: true })
  const bound = bindTab(layout, tabId(NEW_PAGE), PAGE)
  expect(bound.groups.main!.tabs).toEqual([CHAT_TAB, tabId(PAGE)])
  expect(bound.groups.main!.active).toBe(tabId(PAGE))
  expect(bound.tabs[tabId(NEW_PAGE)]).toBeUndefined()
})

test("a browser tab keeps the session it adds to, and a new page takes its placeholder's", () => {
  const layout = targetTab(openTab(DEFAULT_LAYOUT, NEW_PAGE), tabId(NEW_PAGE), "s1")
  const bound = bindTab(layout, tabId(NEW_PAGE), PAGE)
  expect(bound.tabs[tabId(PAGE)]).toEqual({ ...PAGE, target: "s1" })
  expect(tabId(bound.tabs[tabId(PAGE)]!)).toBe(tabId(PAGE))
  expect(targetTab(bound, tabId(PAGE), null).tabs[tabId(PAGE)]).toEqual(PAGE)
  expect(targetTab(bound, tabId(PAGE), "s1")).toBe(bound)
  expect(targetTab(bound, CHAT_TAB, "s1")).toBe(bound)
})

test("reconciling drops what is gone and opens what is new behind the shown tab", () => {
  const layout = withTerminals(1, 2)
  const next = reconcileTabs(layout, (tab) => tab.kind === "terminal" && tab.id === 1, [terminal(3)])
  expect(next.groups.main!.tabs).toEqual([CHAT_TAB, T3, T2])
  expect(next.groups.main!.active).toBe(CHAT_TAB)
})

test("flat tabs follow the tree", () => {
  const layout = splitWith(withTerminals(1), T1, "main", "left", ids())
  expect(flatTabs(layout)).toEqual([T1, CHAT_TAB])
})

test("a stored layout round trips", () => {
  const layout = splitWith(openTab(withTerminals(1), PAGE), T1, "main", "right", ids())
  expect(parseLayout(JSON.stringify(layout))).toEqual(layout)
  const targeted = targetTab(layout, tabId(PAGE), "s1")
  expect(parseLayout(JSON.stringify(targeted))).toEqual(targeted)
})

test.each([null, "", "not json", "{}", '{"version":2}', JSON.stringify({ ...DEFAULT_LAYOUT, root: { kind: "group", id: "missing" } })])(
  "an unusable stored layout falls back to the default: %p",
  (text) => {
    expect(parseLayout(text)).toEqual(DEFAULT_LAYOUT)
  }
)

test("a stored layout is repaired: unknown and duplicate tabs, a pending page, uneven sizes and a missing chat", () => {
  const text = JSON.stringify({
    version: 1,
    root: { kind: "split", id: "s", orientation: "horizontal", children: [{ kind: "group", id: "a" }, { kind: "group", id: "b" }, { kind: "group", id: "a" }], sizes: [1] },
    groups: {
      a: { tabs: [T1, "ghost", T1], active: "ghost", recent: ["ghost"] },
      b: { tabs: [tabId(NEW_PAGE), T1], active: T1, recent: [] },
    },
    tabs: { [T1]: terminal(1), [tabId(NEW_PAGE)]: NEW_PAGE },
    activeGroup: "b",
  })
  const layout = parseLayout(text)
  expect(layout.root).toEqual({ kind: "group", id: "a" })
  expect(layout.groups).toEqual({ a: { tabs: [CHAT_TAB, T1], active: T1, recent: [T1] } })
  expect(layout.activeGroup).toBe("a")
  expect(groupOf(layout, CHAT_TAB)).toBe("a")
})
