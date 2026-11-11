import { expect, test } from "bun:test"

import {
  bindTab,
  CHAT_TAB,
  closeTab,
  DEFAULT_LAYOUT,
  flatTabs,
  focusTab,
  groupBeside,
  groupOf,
  groupOrder,
  MAX_GROUPS,
  moveTab,
  openTab,
  parseLayout,
  keepTab,
  pinTab,
  unpinTab,
  isPinned,
  closeTargets,
  reconcileTabs,
  replaceTab,
  resize,
  splitWith,
  tabId,
  targetTab,
  type CenterLayout,
  type CenterTab,
  type CloseScope,
  type Edge,
  type TabId,
} from "@/center/model"
import { SELF_NODE } from "@/lib/node"

const terminal = (id: number): CenterTab => ({ kind: "terminal", id, node: SELF_NODE })
const T1 = tabId(terminal(1))
const T2 = tabId(terminal(2))
const T3 = tabId(terminal(3))
const PAGE: CenterTab = { kind: "browser", node: SELF_NODE, project: "web/app", page: "page-1" }
const NEW_PAGE: CenterTab = { kind: "browser-new", node: SELF_NODE, project: "web/app", nonce: "n1" }
const WORKTREE = { node: SELF_NODE, worktree: "main" }
const file = (path: string): CenterTab => ({ kind: "file", ...WORKTREE, path })
const diff = (path: string, target: "working" | "staged" = "working"): CenterTab => ({ kind: "diff", ...WORKTREE, path, target })
const A = tabId(file("a.ts"))
const B = tabId(file("b.ts"))
const C = tabId(file("c.ts"))
const PREVIEW = { preview: true, focus: true }
const AT_END_INDEX = Infinity

test("pull request tabs round trip without a node or worktree", () => {
  const tab: CenterTab = { kind: "change-request", host: "forge.example.test", repo: "team/project", number: 12 }
  const id = tabId(tab)
  expect(id).toBe("change-request:forge.example.test/team%2Fproject/12")
  const layout = openTab(DEFAULT_LAYOUT, tab, { focus: true })
  expect(parseLayout(JSON.stringify(layout))).toEqual(layout)
  expect(tabId({ ...tab, host: "other.example.test" })).not.toBe(id)
  expect(parseLayout(JSON.stringify({ ...layout, tabs: { ...layout.tabs, [id]: { ...tab, number: -1 } } }))).toEqual(DEFAULT_LAYOUT)
})

function ids(prefix = "g") {
  let next = 0
  return () => `${prefix}${++next}`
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

test.each([
  ["in the active group opens in the first other one", T1, T1, "main"],
  ["in the first group, active, opens in the next one", T2, T2, "g1"],
  ["out of the active group opens in the active one", T2, T1, "main"],
])("a tab opened from a terminal %s", (_, focused, terminal, group) => {
  const split = splitWith(withTerminals(1, 2), T1, "main", "right", ids())
  expect(groupBeside(focusTab(split, focused), terminal)).toBe(group)
})

test("a tab opened from a terminal alone in one group opens in its own", () => {
  expect(groupBeside(withTerminals(1), T1)).toBe("main")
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

test("file and diff ids name the worktree, the target and the path", () => {
  expect(A).toBe(`file:${SELF_NODE}//main/a.ts`)
  expect(tabId({ kind: "file", node: SELF_NODE, instance: "i/1", worktree: "w 1", path: "src/a.ts" })).toBe(`file:${SELF_NODE}/i%2F1/w%201/src/a.ts`)
  expect(tabId(diff("a.ts", "staged"))).toBe(`diff:${SELF_NODE}//main/staged/a.ts`)
  expect(tabId(diff("a.ts"))).not.toBe(tabId(diff("a.ts", "staged")))
  expect(tabId({ kind: "diff", ...WORKTREE, path: "a.ts", target: "range", base: "b1", revision: "c2" })).toBe(`diff:${SELF_NODE}//main/range@b1..c2/a.ts`)
})

test("a preview takes the place, focus and history of the preview before it", () => {
  const first = openTab(openTab(withTerminals(1), file("a.ts"), PREVIEW), terminal(1), { focus: true })
  const layout = focusTab(first, A)
  const replaced = openTab(layout, file("b.ts"), PREVIEW)
  expect(replaced.groups.main).toEqual({ tabs: [CHAT_TAB, B, T1], active: B, recent: [B, T1, CHAT_TAB], preview: B })
  expect(replaced.tabs[A]).toBeUndefined()
})

test("a kept tab is not replaced: the next preview opens beside it", () => {
  const kept = keepTab(openTab(DEFAULT_LAYOUT, file("a.ts"), PREVIEW), A)
  expect(kept.groups.main!.preview).toBeUndefined()
  const next = openTab(kept, file("b.ts"), PREVIEW)
  expect(next.groups.main!.tabs).toEqual([CHAT_TAB, A, B])
  expect(next.groups.main!.preview).toBe(B)
})

test("opening a tab already open focuses it, and keeps it unless opened as a preview", () => {
  const layout = focusTab(openTab(DEFAULT_LAYOUT, file("a.ts"), PREVIEW), CHAT_TAB)
  const previewed = openTab(layout, file("a.ts"), PREVIEW)
  expect(previewed.groups.main).toMatchObject({ active: A, preview: A })
  const opened = openTab(layout, file("a.ts"), { focus: true })
  expect(opened.groups.main!.active).toBe(A)
  expect(opened.groups.main!.preview).toBeUndefined()
})

test("each group has its own preview", () => {
  const split = splitWith(withTerminals(1), T1, "main", "right", ids())
  const layout = openTab(openTab(split, file("a.ts"), { ...PREVIEW, group: "main" }), file("b.ts"), { ...PREVIEW, group: "g1" })
  expect(layout.groups.main!.preview).toBe(A)
  expect(layout.groups.g1!.preview).toBe(B)
})

test("closing the preview clears it, closing another tab leaves it", () => {
  const layout = openTab(withTerminals(1), file("a.ts"), PREVIEW)
  expect(closeTab(layout, T1).groups.main!.preview).toBe(A)
  expect(closeTab(layout, A).groups.main!.preview).toBeUndefined()
})

test.each<[string, (layout: CenterLayout) => CenterLayout, string]>([
  ["reordering", (layout) => moveTab(layout, A, "main", 0), "main"],
  ["moving to another group", (layout) => moveTab(layout, A, "g1", 0), "g1"],
  ["splitting", (layout) => splitWith(layout, A, "g1", "bottom", ids("n")), "n1"],
])("%s keeps a preview", (_, change, group) => {
  const layout = openTab(splitWith(withTerminals(1), T1, "main", "right", ids()), file("a.ts"), { ...PREVIEW, group: "main" })
  const changed = change(layout)
  expect(groupOf(changed, A)).toBe(group)
  expect(Object.values(changed.groups).some((current) => current.preview === A)).toBe(false)
})

test("replacing a tab keeps its place, focus and preview", () => {
  const layout = openTab(withTerminals(1), diff("a.ts"), PREVIEW)
  const replaced = replaceTab(layout, tabId(diff("a.ts")), diff("b.ts"))
  expect(replaced.groups.main).toEqual({ tabs: [CHAT_TAB, tabId(diff("b.ts")), T1], active: tabId(diff("b.ts")), recent: [tabId(diff("b.ts")), CHAT_TAB], preview: tabId(diff("b.ts")) })
  expect(replaced.tabs[tabId(diff("a.ts"))]).toBeUndefined()
})

test("replacing a tab with one open elsewhere shows that one and closes the first", () => {
  const split = splitWith(openTab(DEFAULT_LAYOUT, file("c.ts")), C, "main", "right", ids())
  const layout = openTab(split, file("a.ts"), { ...PREVIEW, group: "main" })
  const replaced = replaceTab(layout, A, file("c.ts"))
  expect(replaced.tabs[A]).toBeUndefined()
  expect(replaced.groups.main!.preview).toBeUndefined()
  expect(replaced.activeGroup).toBe("g1")
  expect(replaced.groups.g1!.active).toBe(C)
  expect(replaceTab(layout, A, file("a.ts"))).toBe(layout)
})

test("a stored preview round trips, and one no longer in its group is dropped", () => {
  const layout = openTab(DEFAULT_LAYOUT, file("a.ts"), PREVIEW)
  expect(parseLayout(JSON.stringify(layout))).toEqual(layout)
  const stale = { ...layout, groups: { main: { ...layout.groups.main!, preview: B } } }
  expect(parseLayout(JSON.stringify(stale)).groups.main!.preview).toBeUndefined()
})

test("pinning moves a tab after the pinned ones, and unpinning moves it just after them", () => {
  const layout = pinTab(pinTab(withTerminals(3, 2, 1), T2), T3)
  expect(layout.groups.main).toMatchObject({ tabs: [T2, T3, CHAT_TAB, T1], pinned: 2 })
  expect(pinTab(layout, T2)).toBe(layout)
  expect([T2, T3, CHAT_TAB].map((id) => isPinned(layout, id))).toEqual([true, true, false])
  const unpinned = unpinTab(layout, T2)
  expect(unpinned.groups.main).toMatchObject({ tabs: [T3, T2, CHAT_TAB, T1], pinned: 1 })
  expect(unpinTab(unpinned, T2)).toBe(unpinned)
  expect(unpinTab(unpinned, T3).groups.main!.pinned).toBeUndefined()
})

test("pinning a preview keeps it, and a later preview opens after the pinned tabs", () => {
  const layout = pinTab(openTab(DEFAULT_LAYOUT, file("a.ts"), PREVIEW), A)
  expect(layout.groups.main).toEqual({ tabs: [A, CHAT_TAB], active: A, recent: [A, CHAT_TAB], pinned: 1 })
  const previewed = openTab(layout, file("b.ts"), PREVIEW)
  expect(previewed.groups.main).toMatchObject({ tabs: [A, B, CHAT_TAB], preview: B, pinned: 1 })
  expect(openTab(previewed, file("c.ts"), PREVIEW).groups.main).toMatchObject({ tabs: [A, C, CHAT_TAB], preview: C, pinned: 1 })
})

test("closing a pinned tab leaves one fewer pinned, closing another leaves them", () => {
  const layout = pinTab(pinTab(withTerminals(1, 2), T1), T2)
  expect(closeTab(layout, T1).groups.main).toMatchObject({ tabs: [T2, CHAT_TAB], pinned: 1 })
  expect(closeTab(openTab(layout, terminal(3)), T3).groups.main!.pinned).toBe(2)
})

test.each([
  ["a pinned tab dropped after the pinned ones unpins", T1, 3, [T2, CHAT_TAB, T1], 1],
  ["a pinned tab reordered among them stays pinned", T2, 0, [T2, T1, CHAT_TAB], 2],
  ["a pinned tab dropped just after the others stays pinned", T1, 2, [T2, T1, CHAT_TAB], 2],
  ["a tab dropped among the pinned ones pins", CHAT_TAB, 1, [T1, CHAT_TAB, T2], 3],
  ["a tab dropped just after the pinned ones stays unpinned", CHAT_TAB, 2, [T1, T2, CHAT_TAB], 2],
])("within a group, %s", (_, id, index, tabs, pinned) => {
  const layout = pinTab(pinTab(withTerminals(1, 2), T1), T2)
  expect(moveTab(layout, id, "main", index).groups.main).toMatchObject({ tabs, pinned })
})

test.each([
  ["a pinned tab stays pinned, at the end of the pinned ones", T1, AT_END_INDEX, [T3, T1, T2], 2],
  ["a pinned tab dropped first stays pinned there", T1, 0, [T1, T3, T2], 2],
  ["a tab dropped among the pinned ones pins", CHAT_TAB, 0, [CHAT_TAB, T3, T2], 2],
  ["a tab moved to the end stays unpinned", CHAT_TAB, AT_END_INDEX, [T3, T2, CHAT_TAB], 1],
])("into another group, %s", (_, id, index, tabs, pinned) => {
  const split = moveTab(splitWith(withTerminals(1, 2, 3), T3, "main", "right", ids()), T2, "g1", 1)
  const layout = pinTab(pinTab(split, T3), T1)
  const moved = moveTab(layout, id, "g1", index)
  expect(moved.groups.g1).toMatchObject({ tabs, pinned })
  expect(isPinned(moved, T1)).toBe(true)
})

test("a pinned tab split into a new group stays pinned there", () => {
  const layout = pinTab(withTerminals(1, 2), T1)
  const split = splitWith(layout, T1, "main", "right", ids())
  expect(split.groups.g1).toEqual({ tabs: [T1], active: T1, recent: [T1], pinned: 1 })
  expect(split.groups.main!.pinned).toBeUndefined()
})

test("replacing a pinned tab keeps it pinned", () => {
  const layout = pinTab(openTab(DEFAULT_LAYOUT, diff("a.ts"), { focus: true }), tabId(diff("a.ts")))
  expect(isPinned(replaceTab(layout, tabId(diff("a.ts")), diff("b.ts")), tabId(diff("b.ts")))).toBe(true)
})

test.each<[CloseScope, TabId[]]>([
  ["others", [T3, T1]],
  ["right", [T1]],
  ["saved", [T2, T1]],
  ["all", [T3, T2, T1]],
])("closing %s skips the pinned tabs and the chat", (scope, closed) => {
  const layout = pinTab(withTerminals(1, 2, 3, 4), tabId(terminal(4)))
  expect(closeTargets(layout, T2, scope, (id) => id === T3)).toEqual(closed)
})

test("a stored pin round trips, and counts only the pinned tabs still there", () => {
  const layout = pinTab(pinTab(openTab(withTerminals(1, 2), file("a.ts"), PREVIEW), T1), T2)
  expect(parseLayout(JSON.stringify(layout))).toEqual(layout)
  const text = JSON.stringify({ ...layout, groups: { main: { ...layout.groups.main!, tabs: [T1, "ghost", T2, CHAT_TAB, A], pinned: 3 } } })
  expect(parseLayout(text).groups.main).toMatchObject({ tabs: [T1, T2, CHAT_TAB, A], pinned: 2, preview: A })
  const withoutChat = { ...layout, groups: { main: { ...layout.groups.main!, tabs: [T1, T2, A] } }, tabs: { [T1]: terminal(1), [T2]: terminal(2), [A]: file("a.ts") } }
  expect(parseLayout(JSON.stringify(withoutChat)).groups.main!.tabs).toEqual([T1, T2, CHAT_TAB, A])
})

test("a stored preview among the pinned tabs is dropped", () => {
  const layout = pinTab(withTerminals(1), T1)
  const stale = { ...layout, groups: { main: { ...layout.groups.main!, preview: T1 } } }
  expect(parseLayout(JSON.stringify(stale)).groups.main!.preview).toBeUndefined()
})

test("flat tabs follow the tree", () => {
  const layout = splitWith(withTerminals(1), T1, "main", "left", ids())
  expect(flatTabs(layout)).toEqual([T1, CHAT_TAB])
})

test("a stored layout round trips", () => {
  const layout = splitWith(openTab(openTab(withTerminals(1), PAGE), { kind: "merge", ...WORKTREE, path: "a.ts" }), T1, "main", "right", ids())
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
