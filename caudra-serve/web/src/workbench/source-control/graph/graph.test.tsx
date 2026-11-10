import { afterAll, afterEach, beforeAll, expect, jest, mock, test } from "bun:test"
import { act } from "react"

import { tabId, worktreeKey } from "@/center/model"
import { SELF_NODE } from "@/lib/node"
import type { CommitDetail, GitGraph, GitStatus, Tree } from "../../schema"
import { GRAPH_VIEW } from "../file-view"
import { mountSourceControl, unmountAll } from "../testing"

const STATUS: GitStatus = { branch: "main", conflicts: [], staged: [], unstaged: [], untracked: [], truncated: false }
const COMMIT = { body: null, author: "Ada", email: "ada@example.invalid", committed: 1_700_000_000 }
const UPSTREAM = { name: "origin/main", tip: "c3", ahead: 1, behind: 1, merge_base: "c1" }
const MERGE = "merge feature"
const GRAPH: GitGraph = {
  commits: [
    { ...COMMIT, id: "c2", summary: MERGE, parents: ["c1", "f1"], refs: [{ kind: "head", name: "main" }, { kind: "tag", name: "v2" }, { kind: "tag", name: "v2.1" }] },
    { ...COMMIT, id: "f1", summary: "feature work", parents: ["c1"], refs: [] },
  ],
  next: null,
  head: "c2",
  layout: {
    rows: [
      { id: null, kind: "outgoing", column: 0, color: "current", input: [], output: [{ id: "c2", color: "current" }] },
      { id: "c2", kind: "head", column: 0, color: "current", input: [{ id: "c2", color: "current" }], output: [{ id: "c1", color: "current" }, { id: "f1", color: { palette: 0 } }] },
      { id: null, kind: "incoming", column: 0, color: "remote", input: [{ id: "c1", color: "current" }, { id: "f1", color: { palette: 0 } }], output: [{ id: "c1", color: "current" }, { id: "f1", color: { palette: 0 } }] },
      { id: "f1", kind: "node", column: 1, color: { palette: 0 }, input: [{ id: "c1", color: "current" }, { id: "f1", color: { palette: 0 } }], output: [{ id: "c1", color: "current" }] },
    ],
    max_lanes: 2,
  },
  upstream: UPSTREAM,
}
const RENAME = { path: "src/c.ts", from: "old/c.ts", status: "R" as const, stats: { additions: 0, deletions: 0 } }
const DETAIL: CommitDetail = { ...GRAPH.commits[0]!, files: [{ path: "src/a.ts", status: "M", stats: { additions: 1, deletions: 0 } }, RENAME], truncated: false }
const entry = (path: string, kind: "file" | "directory") => ({ path, kind, symlink: false, bytes: 0 })
const WORKTREE_FILES: Record<string, Tree> = { "": { entries: [entry("src", "directory")], truncated: false }, src: { entries: [entry("src/a.ts", "file")], truncated: false } }
const WORKTREE = { node: SELF_NODE, worktree: "w1" }

const HOVER_DELAY_MS = 500
const VIEWPORT_PX = 600
const clientHeight = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientHeight")!

beforeAll(() => { Object.defineProperty(HTMLElement.prototype, "clientHeight", { configurable: true, get: () => VIEWPORT_PX }) })
afterEach(() => { unmountAll(); localStorage.clear() })
afterAll(() => { Object.defineProperty(HTMLElement.prototype, "clientHeight", clientHeight) })

async function mount(children = WORKTREE_FILES) {
  const client = {
    refs: async () => ({ branches: [], remotes: [], tags: [], current: "main", upstream: UPSTREAM, remote_names: ["origin"] }),
    graph: mock(async () => GRAPH),
    commitDetail: mock(async (_id: string) => DETAIL),
    range: mock(async (_base: string, _head: string) => ({ files: DETAIL.files, truncated: false })),
  }
  return { client, ...await mountSourceControl(client, STATUS, children) }
}

const rows = () => [...document.querySelectorAll<HTMLElement>('[role="tree"][aria-label="Commit graph"] [role="treeitem"]')]
const row = (name: string) => rows().find(element => element.getAttribute("aria-label") === name)!

test("rows show the outgoing and incoming changes, each commit's lanes, summary, author and first ref", async () => {
  await mount()

  expect(rows().map(element => element.getAttribute("aria-label"))).toEqual(["Outgoing Changes", MERGE, "Incoming Changes (origin/main)", "feature work"])
  const merge = row(MERGE)
  expect(merge.textContent).toContain("Ada")
  expect(merge.querySelector('[title="main"]')).not.toBeNull()
  expect(merge.textContent).toContain("+2")
  expect(merge.querySelectorAll("svg path").length).toBeGreaterThan(0)
  expect(row("Outgoing Changes").getAttribute("aria-expanded")).toBe("false")
})

test.each([["Incoming Changes (origin/main)", "c3"], ["Outgoing Changes", "c2"]])("%s lists what changed since the merge base, each file opening its change across the range", async (name, tip) => {
  const { client, store } = await mount()

  await act(async () => row(name).click())
  expect(client.range).toHaveBeenCalledWith(UPSTREAM.merge_base, tip)
  expect(row(name).getAttribute("aria-expanded")).toBe("true")
  expect(row("src").getAttribute("aria-expanded")).toBe("true")
  await act(async () => row("src/a.ts, M").click())

  const tab = { kind: "diff" as const, ...WORKTREE, path: "src/a.ts", target: "range" as const, base: UPSTREAM.merge_base, revision: tip }
  expect(store.getState().center.tabs[tabId(tab)]).toEqual(tab)
})

test("a click on a commit lists its files, and a click on a file opens its change in that commit", async () => {
  const { client, store } = await mount()

  await act(async () => row(MERGE).click())
  expect(client.commitDetail).toHaveBeenCalledWith("c2")
  expect(row(MERGE).getAttribute("aria-expanded")).toBe("true")
  await act(async () => row("src/a.ts, M").click())

  const tab = { kind: "diff" as const, node: SELF_NODE, worktree: "w1", path: "src/a.ts", target: "commit" as const, revision: "c2" }
  expect(store.getState().center.tabs[tabId(tab)]).toEqual(tab)
})

test("a renamed file reads new ← old and opens its change from the old path", async () => {
  const { store } = await mount()
  await act(async () => row(MERGE).click())
  const renamed = row(`${RENAME.path}, R`)
  expect(renamed.textContent).toContain(`← ${RENAME.from}`)

  await act(async () => renamed.click())

  const tab = { kind: "diff" as const, ...WORKTREE, path: RENAME.path, from: RENAME.from, target: "commit" as const, revision: "c2" }
  expect(store.getState().center.tabs[tabId(tab)]).toEqual(tab)
})

test("an expanded commit lists its files in folders that fold, until View as List lists them flat", async () => {
  await mount()
  await act(async () => row(MERGE).click())

  expect(row("src").getAttribute("aria-expanded")).toBe("true")
  expect(row("src/a.ts, M").getAttribute("aria-level")).toBe("3")
  await act(async () => row("src").click())
  expect(row("src/a.ts, M")).toBeUndefined()

  await act(async () => document.querySelector<HTMLButtonElement>('button[aria-label="View as List"]')!.click())
  expect(row("src")).toBeUndefined()
  expect(row("src/a.ts, M").textContent).toContain("src")
  expect(localStorage.getItem(GRAPH_VIEW)).toBe("list")
})

test("Open File on a commit's file opens it as it is now and selects it in Files", async () => {
  const { store, router } = await mount()
  await act(async () => row(MERGE).click())

  await act(async () => document.querySelector<HTMLButtonElement>('button[aria-label="Open File src/a.ts"]')!.click())

  const tab = { kind: "file" as const, ...WORKTREE, path: "src/a.ts" }
  expect(store.getState().center.tabs[tabId(tab)]).toEqual(tab)
  expect(store.getState().center.tabs[tabId({ kind: "diff", ...WORKTREE, path: "src/a.ts", target: "commit", revision: "c2" })]).toBeUndefined()
  expect(store.getState().revealPath[worktreeKey(WORKTREE)]?.path).toBe("src/a.ts")
  expect(router.state.location.search).toMatchObject({ panel: "files" })
})

test("Open File is off for a commit's file that the working tree no longer has", async () => {
  await mount({ "": { entries: [entry("src", "directory")], truncated: false }, src: { entries: [], truncated: false } })
  await act(async () => row(MERGE).click())

  expect(document.querySelector<HTMLButtonElement>('button[aria-label="Open File src/a.ts"]')!.disabled).toBe(true)
})

test("a commit file's menu opens the file as that commit left it", async () => {
  const { store } = await mount()
  await act(async () => row(MERGE).click())
  await act(async () => { row("src/a.ts, M").dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, clientX: 1, clientY: 1 })) })

  const item = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(element => element.textContent === "Open File at c2")!
  await act(async () => item.click())

  const tab = { kind: "diff" as const, ...WORKTREE, path: "src/a.ts", target: "revision" as const, revision: "c2" }
  expect(store.getState().center.tabs[tabId(tab)]).toEqual(tab)
})

test("one commit's hover card shows at a time, and leaving the graph or the window closes it", async () => {
  jest.useFakeTimers()
  try {
    await mount()
    const cards = () => [...document.querySelectorAll<HTMLElement>('[data-slot="hover-card-content"]')].map(card => card.textContent)
    const hover = (name: string) => act(async () => {
      row(name).dispatchEvent(new PointerEvent("pointerover", { bubbles: true, pointerType: "mouse" }))
      jest.advanceTimersByTime(HOVER_DELAY_MS)
    })

    await hover(MERGE)
    expect(cards()).toEqual([expect.stringContaining(MERGE)])
    await hover("feature work")
    expect(cards()).toEqual([expect.stringContaining("feature work")])

    const list = row(MERGE).closest<HTMLElement>(".overflow-auto")!
    await act(async () => { list.dispatchEvent(new PointerEvent("pointerout", { bubbles: true, pointerType: "mouse", relatedTarget: document.body })) })
    expect(cards()).toEqual([])

    await hover(MERGE)
    expect(cards()).toHaveLength(1)
    await act(async () => { window.dispatchEvent(new Event("blur")) })
    expect(cards()).toEqual([])
  } finally {
    jest.useRealTimers()
  }
})
