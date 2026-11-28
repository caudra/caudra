import { expect, test } from "bun:test"

import { SELF_NODE } from "@/lib/node"
import { createAppStore } from "@/store"
import { TEST_PAGE } from "@/test/page"
import { compareRefusal, NOTHING_SELECTED, OTHER_WORKTREE, SAME_ITEM, SELECT_A_FILE, SELECT_A_FOLDER, type CompareItem } from "@/workbench/compare"

const WORKTREE = { node: SELF_NODE, worktree: "w1" }
const OTHER = { node: SELF_NODE, worktree: "w2" }
const COMMIT = "0123456789abcdef"
const FILE: CompareItem = { worktree: WORKTREE, path: "src/a.ts", kind: "file" }
const AT_COMMIT: CompareItem = { ...FILE, rev: COMMIT, revLabel: "0123456" }
const FOLDER: CompareItem = { worktree: WORKTREE, path: "src", kind: "folder" }

function store() {
  return createAppStore({
    page: TEST_PAGE,
    fetch: (async () => Response.json({})) as unknown as typeof globalThis.fetch,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
}

test.each<[string, CompareItem, string]>([
  ["a file in the working tree", FILE, "a.ts (Working tree)"],
  ["a file at a commit", AT_COMMIT, "a.ts (0123456)"],
  ["the worktree at a branch", { worktree: WORKTREE, rev: "main", path: "", kind: "folder" }, "main"],
])("selecting %s names it and clearing forgets it", (_, item, label) => {
  const app = store()
  app.getState().setCompareSelection(item)
  expect(app.getState().compareSelection).toEqual({ ...item, label })
  app.getState().clearCompareSelection()
  expect(app.getState().compareSelection).toBeNull()
})

test.each<[string, CompareItem | null, CompareItem, string | null]>([
  ["nothing selected", null, FILE, NOTHING_SELECTED],
  ["a folder selected for a file", FOLDER, FILE, SELECT_A_FILE],
  ["a file selected for a folder", FILE, FOLDER, SELECT_A_FOLDER],
  ["a file selected in another worktree", { ...FILE, worktree: OTHER }, FILE, OTHER_WORKTREE],
  ["the same file selected", FILE, FILE, SAME_ITEM],
  ["the file selected at a commit", AT_COMMIT, FILE, null],
  ["another file selected", { ...FILE, path: "src/b.ts" }, FILE, null],
])("Compare with Selected with %s", (_, selected, target, reason) => {
  expect(compareRefusal(selected && { ...selected, label: "" }, target)).toBe(reason)
})
