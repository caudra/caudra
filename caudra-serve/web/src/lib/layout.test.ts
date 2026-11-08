import { expect, test } from "bun:test"

import { DEFAULT_LAYOUT, panelSearch, readLayout, saveLayout } from "@/lib/layout"

test("deep links accept only known panels and bounded string selections", () => {
  expect(panelSearch({ panel: "files", file: "src/main.ts", diff: "working", browser: "tab-1", cwd: "/untrusted" }))
    .toEqual({ panel: "files", file: "src/main.ts", diff: "working", browser: "tab-1" })
  expect(panelSearch({ panel: "unknown", file: {}, diff: "x".repeat(4097) })).toEqual({})
})

test.each(["terminal", "browser"] as const)("an older %s panel link names the center tab it opens", (panel) => {
  expect(panelSearch({ panel })).toEqual({ center: panel })
})

test("preview links accept only lowercase SHA-256 selections", () => {
  expect(panelSearch({ panel: "preview", media: "a".repeat(64) })).toEqual({ panel: "preview", media: "a".repeat(64) })
  for (const media of ["A".repeat(64), "../secret", "a".repeat(63), null, {}]) expect(panelSearch({ media })).toEqual({})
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
