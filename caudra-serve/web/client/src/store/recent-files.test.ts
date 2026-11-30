import { expect, test } from "bun:test"

import { tabId, type CenterTab } from "@/center/model"
import { SELF_NODE } from "@/lib/node"
import { TEST_PAGE } from "@/test/page"
import { createAppStore, terminalTab, type TokenStorage } from "@/store"
import { MAX_RECENT_FILES, parseRecentFiles, RECENT_FILES_KEY, withRecentFile, type RecentFile } from "@/store/recent-files"

const WORKTREE = { node: SELF_NODE, worktree: "main" }
const PLAN = "docs/plan.md"
const NOTES = "docs/notes.md"
const PLAN_TAB: CenterTab = { kind: "file", ...WORKTREE, path: PLAN }
const NOTES_TAB: CenterTab = { kind: "file", ...WORKTREE, path: NOTES }
const TERMINAL = terminalTab(4, SELF_NODE)

function memoryStorage(): TokenStorage & { items: Map<string, string> } {
  const items = new Map<string, string>()
  return {
    items,
    getItem: (key) => items.get(key) ?? null,
    setItem: (key, value) => void items.set(key, value),
    removeItem: (key) => void items.delete(key),
  }
}

function store(storage: TokenStorage = memoryStorage()) {
  return createAppStore({
    page: TEST_PAGE,
    fetch: async () => Response.json([]),
    storage,
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
}

const paths = (files: RecentFile[]) => files.map((file) => file.path)

test("a file opened again moves to the front once, and the list keeps the newest fifty", () => {
  const many = Array.from({ length: MAX_RECENT_FILES }, (_, index) => ({ ...WORKTREE, path: `file-${index}`, at: index }))

  const files = withRecentFile(many, { ...WORKTREE, path: "file-7" }, 100)
  const grown = withRecentFile(files, { ...WORKTREE, path: PLAN }, 101)

  expect(files.map(({ path, at }) => [path, at]).slice(0, 2)).toEqual([["file-7", 100], ["file-0", 0]])
  expect(files).toHaveLength(MAX_RECENT_FILES)
  expect(paths(grown).slice(0, 2)).toEqual([PLAN, "file-7"])
  expect(grown).toHaveLength(MAX_RECENT_FILES)
  expect(paths(grown)).not.toContain(`file-${MAX_RECENT_FILES - 1}`)
})

test.each([["not JSON", "{"], ["the wrong shape", JSON.stringify([{ path: PLAN }])], ["nothing", null]])("a kept list that is %s reads as empty", (_, stored) => {
  expect(parseRecentFiles(stored)).toEqual([])
})

test("a file opened kept or focused is recorded and kept for the next page, newest first", () => {
  const storage = memoryStorage()
  const first = store(storage)

  first.getState().openCenterTab(PLAN_TAB, { focus: true })
  first.getState().openCenterTab(NOTES_TAB, { focus: true })
  first.getState().focusCenterTab(tabId(PLAN_TAB))

  expect(paths(store(storage).getState().recentFiles)).toEqual([PLAN, NOTES])
})

test("a preview is recorded only once it is kept", () => {
  const app = store()

  app.getState().openCenterTab(PLAN_TAB, { focus: true, preview: true })
  expect(app.getState().recentFiles).toEqual([])

  app.getState().keepCenterTab(tabId(PLAN_TAB))
  expect(paths(app.getState().recentFiles)).toEqual([PLAN])
})

test("a page that starts from a saved layout records none of its files", () => {
  const storage = memoryStorage()
  const first = store(storage)
  first.getState().openCenterTab(PLAN_TAB, { focus: true })
  first.getState().forgetRecentFile(PLAN_TAB)

  const next = store(storage)
  next.getState().openCenterTab(TERMINAL, { focus: true })

  expect(next.getState().recentFiles).toEqual([])
  expect(storage.items.get(RECENT_FILES_KEY)).toBe("[]")
})
