import { afterAll, afterEach, beforeAll, expect, mock, test } from "bun:test"
import { act } from "react"

import { tabId } from "@/center/model"
import { SELF_NODE } from "@/lib/node"
import type { CommitDetail, GitGraph, GitStatus } from "../../schema"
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
const DETAIL: CommitDetail = { ...GRAPH.commits[0]!, files: [{ path: "src/a.ts", status: "M", stats: { additions: 1, deletions: 0 } }], truncated: false }

const VIEWPORT_PX = 600
const clientHeight = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientHeight")!

beforeAll(() => { Object.defineProperty(HTMLElement.prototype, "clientHeight", { configurable: true, get: () => VIEWPORT_PX }) })
afterEach(() => { unmountAll(); localStorage.clear() })
afterAll(() => { Object.defineProperty(HTMLElement.prototype, "clientHeight", clientHeight) })

async function mount() {
  const client = {
    refs: async () => ({ branches: [], remotes: [], tags: [], current: "main", upstream: UPSTREAM, remote_names: ["origin"] }),
    graph: mock(async () => GRAPH),
    commitDetail: mock(async (_id: string) => DETAIL),
  }
  const store = await mountSourceControl(client, STATUS)
  return { client, store }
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
  expect(row("Outgoing Changes").getAttribute("aria-expanded")).toBeNull()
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
