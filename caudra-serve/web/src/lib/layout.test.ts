import { expect, test } from "bun:test"

import { DEFAULT_LAYOUT, draggedWidths, panelSearch, readLayout, saveLayout, type PanelSearch } from "#web/lib/layout"

test("deep links accept only known panels and bounded string selections", () => {
  expect(panelSearch({ panel: "files", file: "src/main.ts", cwd: "/untrusted" })).toEqual({ panel: "files", file: "src/main.ts" })
  expect(panelSearch({ panel: "terminal", file: {}, diff: "x".repeat(4097) })).toEqual({})
})

test.each<[Record<string, unknown>, PanelSearch]>([
  [{ file: 42 }, { file: "42" }],
  [{ diff: "src/a.ts", staged: 1 }, { diff: "src/a.ts", staged: true }],
  [{ diff: "src/a.ts", staged: "yes" }, { diff: "src/a.ts" }],
  [{ file: "src/a.ts", staged: true }, { file: "src/a.ts" }],
])("file and diff links %j read as %j", (search, expected) => {
  expect(panelSearch(search)).toEqual(expected)
})

test("preview links accept only lowercase SHA-256 selections", () => {
  expect(panelSearch({ panel: "preview", media: "a".repeat(64) })).toEqual({ panel: "preview", media: "a".repeat(64) })
  for (const media of ["A".repeat(64), "../secret", "a".repeat(63), null, {}]) expect(panelSearch({ media })).toEqual({})
})

test("a preview link names the version a call showed by bounded strings", () => {
  const version = { artifact: "drawing:/p/flow.excalidraw", media: "a".repeat(64), origin: "tool:call-1" }
  expect(panelSearch({ panel: "preview", ...version })).toEqual({ panel: "preview", ...version })
  expect(panelSearch({ origin: "x".repeat(4097) })).toEqual({})
})

test("task selections are bounded and do not alter the selected session", () => {
  expect(panelSearch({ panel: "tasks", task: "task-7", sessionId: "other" })).toEqual({ panel: "tasks", task: "task-7" })
  expect(panelSearch({ panel: "tasks", task: "x".repeat(4097) })).toEqual({ panel: "tasks" })
})

test("search links open Files with the query and only recognised options", () => {
  expect(panelSearch({ search: "fn main", regex: true, case: 1, word: "yes", ignored: false, include: "**/*.rs", exclude: {} }))
    .toEqual({ panel: "files", search: "fn main", regex: true, case: true, include: "**/*.rs" })
  expect(panelSearch({ search: 42, panel: "changes" })).toEqual({ panel: "changes", search: "42" })
})

test.each([{ search: "" }, { search: "x".repeat(4097) }, { search: {} }, { regex: true, include: "*.rs" }])("an unusable search link is ignored: %p", (search) => {
  expect(panelSearch(search)).toEqual({})
})

test("layout preferences are isolated by session and partial writes retain widths", () => {
  const entries = new Map<string, string>()
  const storage = { getItem: (key: string) => entries.get(key) ?? null, setItem: (key: string, value: string) => { entries.set(key, value) }, removeItem: (key: string) => { entries.delete(key) } }
  saveLayout(storage, "first", { right: 42, sidebar: 18 })
  saveLayout(storage, "first", { panel: "tasks" })
  expect(readLayout(storage, "first")).toEqual({ panel: "tasks", right: 42, sidebar: 18 })
  expect(readLayout(storage, "second")).toEqual(DEFAULT_LAYOUT)
})

test.each(["null", "not json", '{"right":-1,"sidebar":1000,"panel":"invalid"}'])("invalid stored layout falls back safely: %s", (value) => {
  expect(readLayout({ getItem: () => value }, "session")).toEqual(DEFAULT_LAYOUT)
})

test("storage refusal does not prevent reading or changing the layout", () => {
  const refused = () => { throw new Error("Storage is disabled") }
  expect(readLayout({ getItem: refused }, null)).toEqual(DEFAULT_LAYOUT)
  expect(() => saveLayout({ getItem: refused, setItem: refused, removeItem: refused }, null, { panel: "files" })).not.toThrow()
})

const RAIL_PERCENT = 3.3

test.each([
  ["a sidebar and right panel dragged wider", { sidebar: 24, chat: 36, right: 40 }, false, { sidebar: 24, right: 40 }],
  ["a sidebar collapsed to its rail", { sidebar: RAIL_PERCENT, chat: 56.7, right: 40 }, true, { right: 40 }],
  ["a right panel dragged shut", { sidebar: 24, chat: 76, right: 0 }, false, { sidebar: 24 }],
])("%s saves only the widths that show", (_, sizes, railed, saved) => {
  expect(draggedWidths(sizes, railed)).toEqual(saved)
})
