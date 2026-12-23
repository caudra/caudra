import { expect, test } from "bun:test"

import {
  bindOrOpenTab,
  bindTab,
  chatTab,
  chatTabId,
  HOME,
  HOME_TAB,
  focusedSession,
  focusGroup,
  placeChat,
  placeTab,
  targetGroup,
  type ChatPlacement,
  closeTab,
  DEFAULT_LAYOUT,
  dropTabs,
  flatTabs,
  focusTab,
  groupOf,
  groupOrder,
  ALL_SCOPE,
  keepLayout,
  MAX_GROUPS,
  MAX_REVISION_SPEC,
  MAX_SAVED_SCOPES,
  moveTab,
  openTab,
  parseLayout,
  parseLayouts,
  scopeKey,
  storedLayouts,
  keepTab,
  languageTab,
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
  untitledNonces,
  untitledTab,
  untitledTitle,
  type CenterLayout,
  type CenterTab,
  type CloseScope,
  type DropPlacement,
  type Edge,
  type TabId,
} from "@/center/model"
import { nodeIdSchema, nodePrefix, SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"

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

test("app tabs round trip, and a name apps cannot have drops the layout", () => {
  const tab: CenterTab = { kind: "app", app: "issue_board" }
  const id = tabId(tab)
  const layout = openTab(DEFAULT_LAYOUT, tab, { focus: true })
  expect(parseLayout(JSON.stringify(layout))).toEqual(layout)
  expect(parseLayout(JSON.stringify({ ...layout, tabs: { ...layout.tabs, [id]: { ...tab, app: "Issue Board" } } }))).toEqual(DEFAULT_LAYOUT)
})

test("computer desktop tabs round trip, one tab per computer, and a nameless one drops the layout", () => {
  const tab: CenterTab = { kind: "computer", node: SELF_NODE, name: "dev box" }
  const layout = openTab(openTab(DEFAULT_LAYOUT, tab, { focus: true }), tab)
  expect(Object.keys(layout.tabs)).toEqual([HOME_TAB, tabId(tab)])
  expect(parseLayout(JSON.stringify(layout))).toEqual(layout)
  expect(parseLayout(JSON.stringify({ ...layout, tabs: { ...layout.tabs, [tabId(tab)]: { ...tab, name: "" } } }))).toEqual(DEFAULT_LAYOUT)
})

test("search tabs round trip all-project and repository scopes without migrating existing layouts", () => {
  for (const tab of [{ kind: "pull-requests" }, { kind: "pull-requests", host: "forge.example.test:8443", repo: "team/project" }] as const) {
    const layout = openTab(DEFAULT_LAYOUT, tab, { focus: true })
    expect(parseLayout(JSON.stringify(layout))).toEqual(layout)
    expect(layout.version).toBe(DEFAULT_LAYOUT.version)
  }
  expect(tabId({ kind: "pull-requests", host: "FORGE.example.test:8443", repo: "team/project" })).toBe(tabId({ kind: "pull-requests", host: "forge.example.test:8443", repo: "team/project" }))
})

test("untitled tabs and picked languages round trip without migrating existing layouts", () => {
  const untitled = untitledTab([], "n1")
  const layout = languageTab(openTab(openTab(DEFAULT_LAYOUT, untitled), file("a.ts")), A, "Python")
  expect(tabId(untitled)).toBe("untitled:n1")
  expect(parseLayout(JSON.stringify(layout))).toEqual(layout)
  expect(layout.version).toBe(DEFAULT_LAYOUT.version)
  expect(parseLayout(JSON.stringify({ ...layout, tabs: { ...layout.tabs, [tabId(untitled)]: { ...untitled, number: 0 } } }))).toEqual(DEFAULT_LAYOUT)
})

test("a new untitled tab takes the lowest number no other holds", () => {
  const tabs = [untitledTab([], "n1"), { kind: "untitled", nonce: "n3", number: 3 } as const, file("a.ts")]
  expect(untitledTab(tabs, "n2")).toEqual({ kind: "untitled", nonce: "n2", number: 2 })
  expect(untitledTitle(untitledTab([...tabs, untitledTab(tabs, "n2")], "n4"))).toBe("Untitled-4")
  expect(untitledNonces(tabs)).toEqual(["n1", "n3"])
})

test("a picked language sets and clears on editor tabs only", () => {
  const layout = openTab(openTab(DEFAULT_LAYOUT, file("a.ts")), terminal(1))
  const picked = languageTab(layout, A, "Python")
  expect(picked.tabs[A]).toEqual({ kind: "file", ...WORKTREE, path: "a.ts", language: "Python" })
  expect(languageTab(picked, A, "Python")).toBe(picked)
  expect(languageTab(picked, A, null).tabs[A]).toEqual(file("a.ts"))
  expect(languageTab(layout, T1, "Python")).toBe(layout)
})

const NEW_CHAT: CenterTab = { kind: "chat-new", nonce: "first" }
const NEW_CHAT_TAB = tabId(NEW_CHAT)

function ids(prefix = "g") {
  let next = 0
  return () => `${prefix}${++next}`
}

function withTerminals(...numbers: number[]): CenterLayout {
  return numbers.reduce((layout, id) => openTab(layout, terminal(id)), DEFAULT_LAYOUT)
}

/** A layout whose focused chat is a new one, beside terminal 1. */
function withNewChat(): CenterLayout {
  return openTab(withTerminals(1), NEW_CHAT, { focus: true })
}

function sizesOf(layout: CenterLayout): number[] {
  return layout.root.kind === "split" ? layout.root.sizes : []
}

test("opening a tab places it after the shown tab and focuses it only when asked", () => {
  const background = openTab(DEFAULT_LAYOUT, terminal(1))
  expect(background.groups.main!.tabs).toEqual([HOME_TAB, T1])
  expect(background.groups.main!.active).toBe(HOME_TAB)
  const focused = openTab(background, terminal(2), { focus: true })
  expect(focused.groups.main!.tabs).toEqual([HOME_TAB, T2, T1])
  expect(focused.groups.main!.active).toBe(T2)
  expect(openTab(focused, terminal(2))).toBe(focused)
})

test("closing the shown tab shows the one shown before it", () => {
  const layout = focusTab(focusTab(withTerminals(1, 2, 3), T3), T1)
  const closed = closeTab(layout, T1)
  expect(closed.groups.main!.active).toBe(T3)
  expect(closed.tabs[T1]).toBeUndefined()
})

test("Home stays: it never closes, moves, splits, unpins or gives up its place, and outlasts every other tab", () => {
  const layout = withTerminals(1)
  expect(closeTab(layout, HOME_TAB)).toBe(layout)
  expect(moveTab(layout, HOME_TAB, "main", 2)).toBe(layout)
  expect(splitWith(layout, HOME_TAB, "main", "right", ids())).toBe(layout)
  expect(unpinTab(layout, HOME_TAB)).toBe(layout)
  expect(replaceTab(layout, HOME_TAB, NEW_CHAT)).toBe(layout)
  expect(closeTab(layout, T1)).toEqual(DEFAULT_LAYOUT)
})

test("a tab dropped before Home lands just after it, from its own pane or another", () => {
  expect(moveTab(withTerminals(1, 2), T1, "main", 0).groups.main!.tabs).toEqual([HOME_TAB, T1, T2])
  const split = splitWith(withTerminals(1, 2), T1, "main", "right", ids())
  expect(moveTab(split, T1, "main", 0).groups.main).toMatchObject({ tabs: [HOME_TAB, T1, T2], pinned: 1 })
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
  ["in the active group opens in the pane active before", T1, T1, "main"],
  ["in the first group, active, opens in the pane active before", T2, T2, "g1"],
  ["out of the active group opens in the active one", T2, T1, "main"],
])("a tab opened from a tab %s", (_, focused, source, group) => {
  const split = splitWith(withTerminals(1, 2), T1, "main", "right", ids())
  expect(targetGroup(focusTab(split, focused), source, "beside")).toEqual({ group })
})

/** Panes `main` (the new chat and T3), `g1` (T1) and `g2` (T2), left to right. */
function threePanes(): CenterLayout {
  return splitWith(splitWith(withTerminals(1, 2, 3), T1, "main", "right", ids()), T2, "g1", "right", () => "g2")
}

test("a tab opened beside a tab goes to the pane active last, not the first one the tree shows", () => {
  const layout = [HOME_TAB, T2, T1].reduce(focusTab, threePanes())
  expect(groupOrder(layout.root)).toEqual(["main", "g1", "g2"])
  expect(targetGroup(layout, T1, "beside")).toEqual({ group: "g2" })
})

test.each<[string, TabId | undefined]>([
  ["alone in its pane opens in its own", T1],
  ["not open opens in the active pane", "terminal:gone"],
  ["unnamed opens in the active pane", undefined],
])("a tab opened from a tab %s", (_, source) => {
  expect(targetGroup(withTerminals(1), source, "beside")).toEqual({ group: "main" })
})

test.each<[string, TabId | undefined, ReturnType<typeof targetGroup>]>([
  ["the pane after its own", HOME_TAB, { group: "g1" }],
  ["a new pane to the right of the last one", T2, { split: "right", beside: "g2" }],
  ["the pane after the active one when it names no tab", undefined, { group: "g2" }],
])("a tab opened to the side goes to %s", (_, source, placement) => {
  expect(targetGroup(focusTab(threePanes(), T1), source, "side")).toEqual(placement)
})

test("a tab opened to the side of the last pane stays in it once there are the most panes", () => {
  const newId = ids()
  let layout = withTerminals(...Array.from({ length: MAX_GROUPS }, (_, index) => index + 1))
  for (let id = 1; id < MAX_GROUPS; id++) layout = splitWith(layout, tabId(terminal(id)), "main", "right", newId)
  const last = groupOrder(layout.root).at(-1)!
  expect(targetGroup(layout, layout.groups[last]!.active, "side")).toEqual({ group: last })
})

test("a tab placed in a new pane opens kept there, and the active pane stays unless it takes the keyboard", () => {
  const layout = withTerminals(1)
  const quiet = placeTab(layout, file("a.ts"), { split: "right", beside: "main" }, { show: true, preview: true }, ids())
  expect(quiet.groups.g1).toEqual({ tabs: [A], active: A, recent: [A] })
  expect(quiet.activeGroup).toBe("main")
  expect(quiet.recentGroups).toEqual(["main", "g1"])
  expect(placeTab(layout, file("a.ts"), { split: "right", beside: "main" }, { focus: true }, ids()).activeGroup).toBe("g1")
})

test("a tab shown in another pane comes to its front and leaves the active pane", () => {
  const split = focusTab(splitWith(withTerminals(1, 2), T1, "main", "right", ids()), T2)
  const shown = openTab(split, file("a.ts"), { group: "g1", show: true, preview: true })
  expect(shown.groups.g1).toMatchObject({ active: A, preview: A })
  expect(shown.activeGroup).toBe("main")
  expect(openTab(shown, terminal(1), { show: true }).groups.g1!.active).toBe(T1)
  expect(openTab(shown, terminal(1), { show: true }).activeGroup).toBe("main")
})

test("closing the active pane's last tab activates the pane active before it", () => {
  const layout = [HOME_TAB, T2, T1].reduce(focusTab, threePanes())
  const closed = closeTab(layout, T1)
  expect(closed.activeGroup).toBe("g2")
  expect(closed.recentGroups).toEqual(["g2", "main"])
})

test("a stored pane history keeps only the panes the layout has, once each", () => {
  const layout = threePanes()
  const stored = parseLayout(JSON.stringify({ ...layout, recentGroups: ["gone", "g1", "g1", "main"] }))
  expect(stored.recentGroups).toEqual(["g1", "main"])
  expect(parseLayout(JSON.stringify({ ...layout, activeGroup: "gone", recentGroups: ["g2"] })).activeGroup).toBe("g2")
})

test("moving the last tab out of a group removes the group and its split", () => {
  const layout = splitWith(withTerminals(1), T1, "main", "right", ids())
  const moved = moveTab(layout, T1, "main", 0)
  expect(moved.root).toEqual({ kind: "group", id: "main" })
  expect(moved.groups.main!.tabs).toEqual([HOME_TAB, T1])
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
  [T3, 0, [HOME_TAB, T3, T1, T2]],
  [T1, 3, [HOME_TAB, T2, T1, T3]],
  [T1, 4, [HOME_TAB, T2, T3, T1]],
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
  expect(bound.groups.main!.tabs).toEqual([HOME_TAB, tabId(PAGE)])
  expect(bound.groups.main!.active).toBe(tabId(PAGE))
  expect(bound.tabs[tabId(NEW_PAGE)]).toBeUndefined()
})

test("binding a page whose tab is gone opens a fresh one focused", () => {
  const layout = withTerminals(1)
  const opened = bindOrOpenTab(layout, tabId(PAGE), NEW_PAGE)
  expect(opened.groups.main!.tabs).toContain(tabId(NEW_PAGE))
  expect(opened.groups.main!.active).toBe(tabId(NEW_PAGE))
  expect(bindOrOpenTab(openTab(DEFAULT_LAYOUT, PAGE), tabId(PAGE), NEW_PAGE).tabs[tabId(PAGE)]).toBeUndefined()
})

test("a browser tab keeps the session it adds to, and a new page takes its placeholder's", () => {
  const layout = targetTab(openTab(DEFAULT_LAYOUT, NEW_PAGE), tabId(NEW_PAGE), "s1")
  const bound = bindTab(layout, tabId(NEW_PAGE), PAGE)
  expect(bound.tabs[tabId(PAGE)]).toEqual({ ...PAGE, target: "s1" })
  expect(tabId(bound.tabs[tabId(PAGE)]!)).toBe(tabId(PAGE))
  expect(targetTab(bound, tabId(PAGE), null).tabs[tabId(PAGE)]).toEqual(PAGE)
  expect(targetTab(bound, tabId(PAGE), "s1")).toBe(bound)
  expect(targetTab(bound, HOME_TAB, "s1")).toBe(bound)
})

test("reconciling drops what is gone and opens what is new behind the shown tab", () => {
  const layout = withTerminals(1, 2)
  const next = reconcileTabs(layout, (tab) => tab.kind === "terminal" && tab.id === 1, [terminal(3)])
  expect(next.groups.main!.tabs).toEqual([HOME_TAB, T3, T2])
  expect(next.groups.main!.active).toBe(HOME_TAB)
})

test("file and diff ids name the worktree, the target and the path", () => {
  expect(A).toBe(`file:${SELF_NODE}/main/a.ts`)
  expect(tabId({ kind: "file", node: SELF_NODE, worktree: "w/1", path: "src/a.ts" })).toBe(`file:${SELF_NODE}/w%2F1/src/a.ts`)
  expect(tabId(diff("a.ts", "staged"))).toBe(`diff:${SELF_NODE}/main/staged/a.ts`)
  expect(tabId(diff("a.ts"))).not.toBe(tabId(diff("a.ts", "staged")))
  expect(tabId({ kind: "diff", ...WORKTREE, path: "a.ts", target: "range", base: "b1", revision: "c2" })).toBe(`diff:${SELF_NODE}/main/range@b1..c2/a.ts`)
  expect(tabId({ kind: "diff", ...WORKTREE, path: "b/a.ts", from: "a/a.ts", target: "compare", base: "b1" })).toBe(`diff:${SELF_NODE}/main/compare@b1../a%2Fa.ts:b/a.ts`)
})

test("compare ids name the refs of each side, and how they compare", () => {
  const compare: CenterTab = { kind: "compare", ...WORKTREE, base: { rev: "main" }, head: { rev: "feature/x" } }
  expect(tabId(compare)).toBe(`compare:${SELF_NODE}/main/.../main:/feature%2Fx:`)
  expect(tabId({ ...compare, direct: true })).toBe(`compare:${SELF_NODE}/main/../main:/feature%2Fx:`)
  expect(tabId({ ...compare, base: { rev: "main", path: "src" }, head: { path: "src" } })).toBe(`compare:${SELF_NODE}/main/.../main:src/:src`)
})

test("compare, compare diff and merge preview tabs round trip beside the tabs stored before them", () => {
  const tabs: CenterTab[] = [
    { kind: "compare", ...WORKTREE, base: { rev: "main" }, head: {}, direct: true },
    { kind: "compare", ...WORKTREE, base: { rev: "v1", path: "src/a" }, head: { rev: "HEAD", path: "src/b" } },
    { kind: "diff", ...WORKTREE, path: "a.ts", target: "compare", revision: "c2", label: "Working tree vs main", folders: { base: "", head: "" } },
    { kind: "merge-preview", ...WORKTREE, path: "b.ts", from: "a.ts", base: "b1", head: "c2", baseLabel: "main", headLabel: "feature" },
    diff("a.ts"),
    { kind: "merge", ...WORKTREE, path: "a.ts" },
  ]
  const layout = tabs.reduce((opened, tab) => openTab(opened, tab), DEFAULT_LAYOUT)
  expect(parseLayout(JSON.stringify(layout))).toEqual(layout)
  expect(layout.version).toBe(DEFAULT_LAYOUT.version)
  const tooLong = { kind: "compare", ...WORKTREE, base: { rev: "x".repeat(MAX_REVISION_SPEC + 1) }, head: {} }
  expect(parseLayout(JSON.stringify({ ...layout, tabs: { ...layout.tabs, [tabId(tabs[0]!)]: tooLong } })).tabs[tabId(tabs[0]!)]).toBeUndefined()
})

test("a preview takes the place, focus and history of the preview before it", () => {
  const first = openTab(openTab(withTerminals(1), file("a.ts"), PREVIEW), terminal(1), { focus: true })
  const layout = focusTab(first, A)
  const replaced = openTab(layout, file("b.ts"), PREVIEW)
  expect(replaced.groups.main).toEqual({ tabs: [HOME_TAB, B, T1], active: B, recent: [B, T1, HOME_TAB], preview: B, pinned: 1 })
  expect(replaced.tabs[A]).toBeUndefined()
})

test("a kept tab is not replaced: the next preview opens beside it", () => {
  const kept = keepTab(openTab(DEFAULT_LAYOUT, file("a.ts"), PREVIEW), A)
  expect(kept.groups.main!.preview).toBeUndefined()
  const next = openTab(kept, file("b.ts"), PREVIEW)
  expect(next.groups.main!.tabs).toEqual([HOME_TAB, A, B])
  expect(next.groups.main!.preview).toBe(B)
})

test("opening a tab already open focuses it, and keeps it unless opened as a preview", () => {
  const layout = focusTab(openTab(DEFAULT_LAYOUT, file("a.ts"), PREVIEW), HOME_TAB)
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
  expect(replaced.groups.main).toEqual({ tabs: [HOME_TAB, tabId(diff("b.ts")), T1], active: tabId(diff("b.ts")), recent: [tabId(diff("b.ts")), HOME_TAB], preview: tabId(diff("b.ts")), pinned: 1 })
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
  expect(layout.groups.main).toMatchObject({ tabs: [HOME_TAB, T2, T3, T1], pinned: 3 })
  expect(pinTab(layout, T2)).toBe(layout)
  expect([HOME_TAB, T2, T3, T1].map((id) => isPinned(layout, id))).toEqual([true, true, true, false])
  const unpinned = unpinTab(layout, T2)
  expect(unpinned.groups.main).toMatchObject({ tabs: [HOME_TAB, T3, T2, T1], pinned: 2 })
  expect(unpinTab(unpinned, T2)).toBe(unpinned)
  expect(unpinTab(unpinned, T3).groups.main!.pinned).toBe(1)
})

test("pinning a preview keeps it, and a later preview opens after the pinned tabs", () => {
  const layout = pinTab(openTab(DEFAULT_LAYOUT, file("a.ts"), PREVIEW), A)
  expect(layout.groups.main).toEqual({ tabs: [HOME_TAB, A], active: A, recent: [A, HOME_TAB], pinned: 2 })
  const previewed = openTab(layout, file("b.ts"), PREVIEW)
  expect(previewed.groups.main).toMatchObject({ tabs: [HOME_TAB, A, B], preview: B, pinned: 2 })
  expect(openTab(previewed, file("c.ts"), PREVIEW).groups.main).toMatchObject({ tabs: [HOME_TAB, A, C], preview: C, pinned: 2 })
})

test("closing a pinned tab leaves one fewer pinned, closing another leaves them", () => {
  const layout = pinTab(pinTab(withTerminals(1, 2), T1), T2)
  expect(closeTab(layout, T1).groups.main).toMatchObject({ tabs: [HOME_TAB, T2], pinned: 2 })
  expect(closeTab(openTab(layout, terminal(3)), T3).groups.main!.pinned).toBe(3)
})

test.each([
  ["a pinned tab dropped after the pinned ones unpins", T1, 4, [HOME_TAB, T2, T3, T1], 2],
  ["a pinned tab reordered among them stays pinned", T2, 1, [HOME_TAB, T2, T1, T3], 3],
  ["a pinned tab dropped just after the others stays pinned", T1, 3, [HOME_TAB, T2, T1, T3], 3],
  ["a tab dropped among the pinned ones pins", T3, 2, [HOME_TAB, T1, T3, T2], 4],
  ["a tab dropped before Home lands after it and pins", T3, 0, [HOME_TAB, T3, T1, T2], 4],
  ["a tab dropped just after the pinned ones stays unpinned", T3, 3, [HOME_TAB, T1, T2, T3], 3],
])("within a group, %s", (_, id, index, tabs, pinned) => {
  const layout = pinTab(pinTab(withTerminals(1, 2, 3), T1), T2)
  expect(moveTab(layout, id, "main", index).groups.main).toMatchObject({ tabs, pinned })
})

const T4 = tabId(terminal(4))

test.each([
  ["a pinned tab stays pinned, at the end of the pinned ones", T1, AT_END_INDEX, [T3, T1, T2], 2],
  ["a pinned tab dropped first stays pinned there", T1, 0, [T1, T3, T2], 2],
  ["a tab dropped among the pinned ones pins", T4, 0, [T4, T3, T2], 2],
  ["a tab moved to the end stays unpinned", T4, AT_END_INDEX, [T3, T2, T4], 1],
])("into another group, %s", (_, id, index, tabs, pinned) => {
  const split = moveTab(splitWith(withTerminals(1, 2, 3), T3, "main", "right", ids()), T2, "g1", 1)
  const layout = openTab(pinTab(pinTab(split, T3), T1), terminal(4), { group: "main" })
  const moved = moveTab(layout, id, "g1", index)
  expect(moved.groups.g1).toMatchObject({ tabs, pinned })
  expect(isPinned(moved, T1)).toBe(true)
})

test("a pinned tab split into a new group stays pinned there", () => {
  const layout = pinTab(withTerminals(1, 2), T1)
  const split = splitWith(layout, T1, "main", "right", ids())
  expect(split.groups.g1).toEqual({ tabs: [T1], active: T1, recent: [T1], pinned: 1 })
  expect(split.groups.main!.pinned).toBe(1)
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
])("closing %s skips the pinned tabs", (scope, closed) => {
  const layout = pinTab(withTerminals(1, 2, 3, 4), tabId(terminal(4)))
  expect(closeTargets(layout, T2, scope, (id) => id === T3)).toEqual(closed)
})

test("a stored pin round trips, counts only the pinned tabs still there, and Home comes back first and pinned", () => {
  const layout = pinTab(pinTab(openTab(withTerminals(1, 2), file("a.ts"), PREVIEW), T1), T2)
  expect(parseLayout(JSON.stringify(layout))).toEqual(layout)
  const text = JSON.stringify({ ...layout, groups: { main: { ...layout.groups.main!, tabs: [T1, "ghost", T2, HOME_TAB, A], pinned: 3 } } })
  expect(parseLayout(text).groups.main).toMatchObject({ tabs: [HOME_TAB, T1, T2, A], pinned: 3, preview: A })
  const withoutHome = { ...layout, groups: { main: { ...layout.groups.main!, tabs: [T1, T2, A], pinned: 2 } }, tabs: { [T1]: terminal(1), [T2]: terminal(2), [A]: file("a.ts") } }
  expect(parseLayout(JSON.stringify(withoutHome)).groups.main).toMatchObject({ tabs: [HOME_TAB, T1, T2, A], pinned: 3 })
})

test("a stored layout with Home in a later pane keeps it there, first and pinned", () => {
  const split = splitWith(withTerminals(1, 2), T1, "main", "right", ids())
  const stored = {
    ...split,
    groups: { main: { tabs: [T2], active: T2, recent: [T2] }, g1: { tabs: [T1, HOME_TAB], active: T1, recent: [T1] } },
  }
  const layout = parseLayout(JSON.stringify(stored))
  expect(layout.groups.g1).toMatchObject({ tabs: [HOME_TAB, T1], pinned: 1 })
  expect(layout.groups.main!.tabs).toEqual([T2])
})

test("a stored preview among the pinned tabs is dropped", () => {
  const layout = pinTab(withTerminals(1), T1)
  const stale = { ...layout, groups: { main: { ...layout.groups.main!, preview: T1 } } }
  expect(parseLayout(JSON.stringify(stale)).groups.main!.preview).toBeUndefined()
})

test("flat tabs follow the tree", () => {
  const layout = splitWith(withTerminals(1), T1, "main", "left", ids())
  expect(flatTabs(layout)).toEqual([T1, HOME_TAB])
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

test("a stored layout is repaired: unknown and duplicate tabs, a pending page, uneven sizes and a stale chat", () => {
  const text = JSON.stringify({
    version: 2,
    chat: "ghost",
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
  expect(layout.groups).toEqual({ a: { tabs: [HOME_TAB, T1], active: T1, recent: [T1, HOME_TAB], pinned: 1 } })
  expect(layout.activeGroup).toBe("a")
  expect(layout.chat).toBeNull()
})

test("a layout from before chat tabs keeps its one chat as a new chat in place", () => {
  const text = JSON.stringify({
    version: 1,
    root: { kind: "group", id: "main" },
    groups: { main: { tabs: [T1, "chat"], active: "chat", recent: ["chat", T1], pinned: 1 } },
    tabs: { [T1]: terminal(1), chat: { kind: "chat" } },
    activeGroup: "main",
  })
  expect(parseLayout(text)).toEqual({
    ...DEFAULT_LAYOUT,
    groups: { main: { tabs: [HOME_TAB, T1, NEW_CHAT_TAB], active: NEW_CHAT_TAB, recent: [NEW_CHAT_TAB, T1, HOME_TAB], pinned: 2 } },
    tabs: { [HOME_TAB]: HOME, [T1]: terminal(1), [NEW_CHAT_TAB]: NEW_CHAT },
    chat: NEW_CHAT_TAB,
  })
})

const SESSION_A = chatTab("a", SELF_NODE)
const SESSION_B = chatTab("b", SELF_NODE)
const CHAT_A = tabId(SESSION_A)
const CHAT_B = tabId(SESSION_B)

test("a chat tab's id names its session, and a stored one round trips", () => {
  expect(CHAT_A).toBe("chat:a")
  expect(chatTabId("a/b")).toBe("chat:a%2Fb")
  const layout = placeChat(DEFAULT_LAYOUT, chatTab("a", testNodeId("L")), "tab", ids())
  expect(parseLayout(JSON.stringify(layout))).toEqual(layout)
})

test("a stored tab that named a process of its node loads without it", () => {
  const layout = placeChat(DEFAULT_LAYOUT, chatTab("a", testNodeId("L")), "tab", ids())
  const stored = { ...layout, tabs: Object.fromEntries(Object.entries(layout.tabs).map(([id, tab]) => [id, { ...tab, instance: "i1" }])) }
  expect(parseLayout(JSON.stringify(stored))).toEqual(layout)
})

test("the focused chat is the chat shown last in the active pane", () => {
  const layout = placeChat(placeChat(withTerminals(1), SESSION_A, "tab", ids()), SESSION_B, "tab", ids())
  expect(layout.chat).toBe(CHAT_B)
  expect(focusedSession(focusTab(layout, T1))).toBe("b")
  expect(focusTab(layout, CHAT_A).chat).toBe(CHAT_A)
  const split = splitWith(layout, CHAT_A, "main", "right", ids())
  expect(split.chat).toBe(CHAT_A)
  expect(focusGroup(split, "main").chat).toBe(CHAT_B)
  expect(closeTab(focusTab(split, CHAT_B), CHAT_B).chat).toBe(CHAT_A)
})

test("closing the focused chat falls back to the active pane's chat shown last", () => {
  const layout = focusTab(placeChat(placeChat(withTerminals(1), SESSION_A, "tab", ids()), SESSION_B, "tab", ids()), T1)
  expect(closeTab(layout, CHAT_B).chat).toBe(CHAT_A)
  expect(focusedSession(closeTab(closeTab(layout, CHAT_B), CHAT_A))).toBeNull()
})

test.each<[string, ChatPlacement, string[]]>([
  ["route leaves the tabs", "route", [HOME_TAB, NEW_CHAT_TAB, T1]],
  ["follow shows it in the focused chat", "follow", [HOME_TAB, CHAT_A, T1]],
  ["retarget shows it in the focused chat", "retarget", [HOME_TAB, CHAT_A, T1]],
  ["tab takes the focused new chat's place", "tab", [HOME_TAB, CHAT_A, T1]],
  ["group places it at the index", { group: "main", index: 3 }, [HOME_TAB, NEW_CHAT_TAB, T1, CHAT_A]],
  ["bind takes the new chat's place", { bind: NEW_CHAT_TAB }, [HOME_TAB, CHAT_A, T1]],
])("placing a chat not yet open: %s", (_, placement, tabs) => {
  const placed = placeChat(withNewChat(), SESSION_A, placement, ids())
  expect(placed.groups.main!.tabs).toEqual(tabs)
  if (placement !== "route") expect(placed.chat).toBe(CHAT_A)
})

test("with no chat focused, a chat opens in a tab beside Home, which stays", () => {
  expect(placeChat(withTerminals(1), SESSION_A, "follow", ids()).groups.main!.tabs).toEqual([HOME_TAB, CHAT_A, T1])
})

test("placing a chat beside a pane splits it, or opens a tab when that pane is gone", () => {
  const split = placeChat(DEFAULT_LAYOUT, SESSION_A, { split: "right", beside: "main" }, ids())
  expect(groupOrder(split.root)).toEqual(["main", "g1"])
  expect(split.groups.g1!.tabs).toEqual([CHAT_A])
  expect(split.chat).toBe(CHAT_A)
  const missing = placeChat(DEFAULT_LAYOUT, SESSION_A, { split: "right", beside: "gone" }, ids())
  expect(missing.groups.main!.tabs).toEqual([HOME_TAB, CHAT_A])
})

test("a new tab opens beside the focused chat when that chat shows a session", () => {
  const layout = placeChat(placeChat(withNewChat(), SESSION_A, "tab", ids()), SESSION_B, "tab", ids())
  expect(layout.groups.main!.tabs).toEqual([HOME_TAB, CHAT_A, CHAT_B, T1])
})

test("placing a chat already open focuses it, unless the address follows the focused chat, and moves it when told where", () => {
  const layout = focusTab(placeChat(withTerminals(1), SESSION_A, "tab", ids()), T1)
  expect(placeChat(layout, SESSION_A, "follow", ids())).toBe(layout)
  expect(placeChat(layout, SESSION_B, "background", ids())).toBe(layout)
  expect(placeChat(placeChat(layout, SESSION_B, "tab", ids()), SESSION_A, "follow", ids()).chat).toBe(CHAT_A)
  expect(placeChat(layout, SESSION_A, "retarget", ids()).groups.main!.active).toBe(CHAT_A)
  const split = splitWith(layout, T1, "main", "right", ids())
  expect(groupOf(placeChat(split, SESSION_A, { group: "g1" }, ids()), CHAT_A)).toBe("g1")
  expect(groupOf(placeChat(split, SESSION_A, { split: "bottom", beside: "g1" }, ids("s")), CHAT_A)).toBe("s1")
})

test("binding a new chat whose placeholder is gone places it as a new tab would", () => {
  expect(placeChat(withNewChat(), SESSION_A, { bind: "chat-new:gone" }, ids()).groups.main!.tabs).toEqual([HOME_TAB, CHAT_A, T1])
})

const LINKED = testNodeId("L")
const PROJECT_ROW = { root: "/work/app", sessions: "/api/n/self/projects/app/sessions" }
const MAIN_ROW = { root: "/work/app", sessions: "/api/n/self/worktrees/main/sessions" }

test("a project's row and its main checkout's row keep layouts apart, as do two nodes, and no row is every project", () => {
  const keys = [null, PROJECT_ROW, MAIN_ROW, { ...MAIN_ROW, node: LINKED, sessions: `/api/n/${LINKED}/worktrees/main/sessions` }].map(scopeKey)
  expect(keys[0]).toBe(ALL_SCOPE)
  expect(new Set(keys).size).toBe(keys.length)
})

test("saved layouts come back as kept, each repaired, and storage that holds something else keeps none", () => {
  const layouts = keepLayout(keepLayout({}, null, withTerminals(1), 1), MAIN_ROW, withTerminals(2), 2)
  const stored = JSON.parse(storedLayouts(layouts))
  stored.sets[scopeKey(null)].layout.tabs = "broken"
  stored.sets["elsewhere"] = stored.sets[scopeKey(MAIN_ROW)]

  expect(parseLayouts(storedLayouts(layouts))).toEqual(layouts)
  expect(parseLayouts(JSON.stringify(stored))).toEqual({ ...layouts, [scopeKey(null)]: { scope: null, layout: DEFAULT_LAYOUT, used: 1 } })
  expect(parseLayouts("{\"version\":2,\"sets\":{}}")).toEqual({})
  expect(parseLayouts("not json")).toEqual({})
})

const FINGERPRINT = "aLRxlCJBsQD_nG7nv3s6O5meCw9QWEyLt6OaKRAMFo0"
const REMOTE = nodeIdSchema.parse(FINGERPRINT)

test("layouts saved before node ids took their node_ form keep their remote tabs pinned, active, recent and previewed", () => {
  const remote = (path: string): CenterTab => ({ kind: "file", node: REMOTE, worktree: "main", path })
  const pinned = openTab(DEFAULT_LAYOUT, { kind: "terminal", id: 1, node: REMOTE }, { focus: true })
  const layout = openTab(openTab(pinTab(pinned, pinned.groups.main!.active), remote("a.ts"), { focus: true }), remote("b.ts"), PREVIEW)
  const row = { root: "/work/app", sessions: `${nodePrefix(REMOTE)}/worktrees/main/sessions`, node: REMOTE }
  const layouts = keepLayout({}, row, layout, 1)
  const legacy = (saved: string) => saved.replaceAll(REMOTE, FINGERPRINT)

  expect(layout.groups.main).toMatchObject({ pinned: 2, active: tabId(remote("b.ts")), preview: tabId(remote("b.ts")) })
  expect(legacy(JSON.stringify(layout))).not.toContain(REMOTE)
  expect(parseLayout(legacy(JSON.stringify(layout)))).toEqual(layout)
  expect(parseLayouts(legacy(storedLayouts(layouts)))).toEqual(layouts)
})

test("past the limit the layout shown longest ago goes, never the one kept now", () => {
  const rows = Array.from({ length: MAX_SAVED_SCOPES }, (_, index) => ({ root: `/work/${index}`, sessions: `/api/n/self/worktrees/${index}/sessions` }))
  const full = rows.reduce((layouts, row, index) => keepLayout(layouts, row, DEFAULT_LAYOUT, index + 1), {} as ReturnType<typeof parseLayouts>)
  const kept = keepLayout(full, null, DEFAULT_LAYOUT, 0)

  expect(Object.keys(kept)).toHaveLength(MAX_SAVED_SCOPES)
  expect(kept[scopeKey(rows[0]!)]).toBeUndefined()
  expect(kept[ALL_SCOPE]).toBeDefined()
})

test("a stored layout that names an incognito chat comes back without it", () => {
  const layout = openTab(DEFAULT_LAYOUT, { kind: "incognito", id: "private" }, { focus: true })

  expect(parseLayout(JSON.stringify(layout))).toEqual(DEFAULT_LAYOUT)
})

test.each<[string, DropPlacement, TabId[][]]>([
  ["on a pane", { group: "main" }, [[HOME_TAB, "a.ts", "b.ts", T1], ["open.ts"]]],
  ["before a tab", { group: "main", index: 1 }, [[HOME_TAB, "a.ts", "b.ts", T1], ["open.ts"]]],
  ["after every tab", { group: "main", index: 2 }, [[HOME_TAB, T1, "a.ts", "b.ts"], ["open.ts"]]],
  ["on another pane", { group: "g1" }, [[HOME_TAB, T1], ["open.ts", "a.ts", "b.ts"]]],
  ["on an edge", { split: "right", beside: "g1" }, [[HOME_TAB, T1], ["open.ts"], ["a.ts", "b.ts"]]],
])("files dropped %s open there in order, kept", (_, placement, expected) => {
  const open = file("open.ts")
  const layout = splitWith(openTab(withTerminals(1), open, { preview: true }), tabId(open), "main", "right", ids())
  const named = (group: TabId[]) => group.map((id) => (id.startsWith("file:") ? id.slice(id.lastIndexOf("/") + 1) : id))

  const dropped = dropTabs(focusTab(layout, HOME_TAB), [file("a.ts"), file("b.ts")], placement, ids("n"))

  expect(groupOrder(dropped.root).map((group) => named(dropped.groups[group]!.tabs))).toEqual(expected)
  expect(Object.values(dropped.groups).every((group) => group.preview === undefined)).toBe(true)
  expect(named([dropped.groups[dropped.activeGroup]!.active])).toEqual(["b.ts"])
})

test("an open file dropped on another pane moves there", () => {
  const layout = splitWith(openTab(withTerminals(1), file("a.ts")), T1, "main", "right", ids())
  const dropped = dropTabs(layout, [file("a.ts")], { group: "g1" }, ids("n"))
  expect(groupOf(dropped, tabId(file("a.ts")))).toBe("g1")
  expect(dropped.groups.main!.tabs).toEqual([HOME_TAB])
})
