import { afterAll, afterEach, beforeAll, expect, jest, mock, spyOn, test } from "bun:test"
import { act } from "react"

import { tabId, worktreeKey } from "@/center/model"
import type { Repo } from "@/integrations/schema"
import { stackLabel } from "#web/components/badge-stack"
import { CONNECTION, DESCRIPTOR, HOST, REPO, REQUEST } from "#web/integrations/testing"
import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import type { AppStore } from "@/store"
import { WorkbenchError } from "@/workbench/client"
import { HEAD, SELECT_A_FOLDER } from "@/workbench/compare"
import { COMPARE_TITLES } from "../../compare-selection"
import type { CommitDetail, FetchRequest, GitGraph, GitRefs, GitStatus, GraphQuery, Tree } from "@/workbench/schema"
import { GRAPH_VIEW } from "../file-view"
import { mountSourceControl, unmountAll } from "../testing"
import { SYNC } from "../toolbar"
import { FETCH_MORE_COMMITS } from "../use-git"
import { AUTO_SOURCE, GRAPH_SOURCE_KEY } from "./graph-source"
import { originTarget } from "./origin"
import { COMPARE_WITH, COMPARE_WITH_CURRENT, COMPARE_WITH_HEAD, COMPARE_WITH_WORKING_TREE, OPEN_COMPARISON, REFS_NOUN } from "./row"
import { BRANCH_FILTER, NO_BRANCH_MATCHES } from "./source-menu"
import { MAX_SEEK_PAGES, PAGE } from "./use-graph"

const STATUS: GitStatus = { branch: "main", conflicts: [], staged: [], unstaged: [], untracked: [], truncated: false, operation: null }
const COMMIT = { body: null, author: "Ada", email: "ada@example.invalid", committed: 1_700_000_000, boundary: false, remote_only: false }
const UPSTREAM = { name: "origin/main", tip: "c3", ahead: 1, behind: 1, merge_base: "c1" }
const MERGE = "merge feature"
const FEATURE = "feature"
const FULL_FEATURE = `refs/heads/${FEATURE}`
const FULL_MAIN = "refs/heads/main"
const BRANCH_STATES = {
  default: { name: UPSTREAM.name, target: UPSTREAM.tip },
  branches: [
    { name: "main", kind: "branch" as const, upstream: { name: UPSTREAM.name, ahead: UPSTREAM.ahead, behind: UPSTREAM.behind }, base: null },
    { name: FEATURE, kind: "branch" as const, upstream: null, base: { state: "merged" as const } },
  ],
}
const MAIN_LABEL = `[title="main\n1 ahead of, 1 behind ${UPSTREAM.name}"]`
const FEATURE_LABEL = `[title="${FEATURE}\nMerged into ${UPSTREAM.name}"]`
const COMMAND = { stdout: "", stderr: "", truncated: false }
const CONFLICT = 409
const GRAPH: GitGraph = {
  origins: {},
  commits: [
    { ...COMMIT, id: "c2", summary: MERGE, parents: ["c1", "f1"], refs: [{ kind: "head", name: "main" }, { kind: "tag", name: "v2" }, { kind: "tag", name: "v2.1" }] },
    { ...COMMIT, id: "f1", summary: "feature work", parents: ["c1"], refs: [{ kind: "branch", name: FEATURE }] },
  ],
  next: null,
  head: "c2",
  shallow: false,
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
const DETAIL: CommitDetail = { ...GRAPH.commits[0]!, origin: null, files: [{ path: "src/a.ts", status: "M", stats: { additions: 1, deletions: 0 } }, RENAME], truncated: false, total: 2, web_url: null }
const entry = (path: string, kind: "file" | "directory") => ({ path, kind, symlink: false, bytes: 0, ignored: false })
const WORKTREE_FILES: Record<string, Tree> = { "": { entries: [entry("src", "directory")], truncated: false }, src: { entries: [entry("src/a.ts", "file")], truncated: false } }
const WORKTREE = { node: SELF_NODE, worktree: "w1" }

const HOVER_DELAY_MS = 500
const COMMITS_PAGE = "https://example.com/team/repo/commit/"
const OPEN_ON_HOST = "Open on example.com"
const VIEWPORT_PX = 600
const clientHeight = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientHeight")!

beforeAll(() => { Object.defineProperty(HTMLElement.prototype, "clientHeight", { configurable: true, get: () => VIEWPORT_PX }) })
afterEach(() => { unmountAll(); localStorage.clear() })
afterAll(() => { Object.defineProperty(HTMLElement.prototype, "clientHeight", clientHeight) })

const SHALLOW: GitGraph = { ...GRAPH, shallow: true, commits: [GRAPH.commits[0]!, { ...GRAPH.commits[1]!, boundary: true }] }
const SHALLOW_NOTICE = "History is shallow: older commits were not cloned"

const REFS: GitRefs = {
  branches: [{ name: "main", target: "c2" }, { name: FEATURE, target: "f1" }], remotes: [{ name: UPSTREAM.name, target: UPSTREAM.tip }], tags: [],
  current: "main", upstream: UPSTREAM, remote_names: ["origin"], branch_states: BRANCH_STATES, fetched_at: null,
}

async function mount(children = WORKTREE_FILES, graph: GitGraph | ((query: GraphQuery) => GitGraph) = GRAPH, detail: CommitDetail = DETAIL, refs: Partial<GitRefs> = {}, worktree: object = {}, prepare?: (store: AppStore) => void) {
  const client = {
    refs: async () => ({ ...REFS, ...refs }),
    graph: mock(async (query: GraphQuery) => typeof graph === "function" ? graph(query) : graph),
    fetchRemote: mock(async (_request?: FetchRequest) => COMMAND),
    commitDetail: mock(async (_id: string) => detail),
    range: mock(async (_base: string, _head: string) => ({ files: DETAIL.files, truncated: false, total: 2 })),
    deleteTag: mock(async (_name: string) => COMMAND),
    deleteRemoteBranch: mock(async (_name: string) => COMMAND),
    switchBranch: mock(async (_name: string) => COMMAND),
    fastForwardSwitch: mock(async (_name: string) => COMMAND),
    deleteBranch: mock(async (_name: string, force?: boolean) => {
      if (!force) throw new WorkbenchError(CONFLICT, `${FEATURE} is not fully merged`)
      return COMMAND
    }),
  }
  return { client, ...await mountSourceControl(client, STATUS, children, worktree, prepare) }
}

const rows = () => [...document.querySelectorAll<HTMLElement>('[role="tree"][aria-label="Commit graph"] [role="treeitem"]')]
const row = (name: string) => rows().find(element => element.getAttribute("aria-label") === name)!

test("rows show the outgoing and incoming changes, each commit's lanes, summary, author and first ref", async () => {
  await mount()

  expect(rows().map(element => element.getAttribute("aria-label"))).toEqual(["Outgoing Changes", MERGE, "Incoming Changes (origin/main)", "feature work"])
  const merge = row(MERGE)
  expect(merge.textContent).toContain("Ada")
  expect(merge.querySelector(MAIN_LABEL)!.textContent).toBe("main↑1↓1")
  expect(merge.textContent).toContain("+2")
  expect(merge.querySelectorAll("svg path").length).toBeGreaterThan(0)
  expect(row("Outgoing Changes").getAttribute("aria-expanded")).toBe("false")
  expect(document.body.textContent).not.toContain(SHALLOW_NOTICE)
  expect(merge.querySelector("path[stroke-dasharray]")).toBeNull()
})

test("a branch the default branch has every commit of reads as merged into it", async () => {
  await mount()

  const label = row("feature work").querySelector(FEATURE_LABEL)!
  expect(label.querySelector('[aria-label="Merged"]')).not.toBeNull()
})

test("an open change request shows after its head commit's labels and opens its tab, and a merged one at an unmerged branch reads as merged by it", async () => {
  const merged = { ...REQUEST, number: 7, head_sha: "f1", state: "merged" as const }
  const changeRequests = mock(async (_repo: Repo, query?: { state?: string }) => ({ items: query?.state === "open" ? [{ ...REQUEST, head_sha: "c2" }] : [merged], next_cursor: null }))
  const unmerged = { branch_states: { ...BRANCH_STATES, branches: [{ ...BRANCH_STATES.branches[1]!, base: { state: "unmerged" as const, ahead: 1 } }] } }
  const openCenterTab = mock((_tab: object, _options?: object) => {})
  await mount(WORKTREE_FILES, GRAPH, DETAIL, unmerged, { remotes: [{ name: "origin", host: HOST, path: REPO }] }, store => {
    store.setState({ integrations: { integrations: [DESCRIPTOR], connections: [CONNECTION] }, integrationsClient: { ...store.getState().integrationsClient, changeRequests }, refreshIntegrations: async () => {}, openCenterTab })
  })
  await act(() => new Promise<void>(resolve => setTimeout(resolve, 0)))

  expect(row(FEATURE_WORK).querySelector(`[title="${FEATURE}\nMerged by #${merged.number}"] [aria-label="Merged"]`)).not.toBeNull()
  const pill = row(MERGE).querySelector<HTMLButtonElement>(`[aria-label="Open #${REQUEST.number}"]`)!
  expect(pill.title).toBe(`${REQUEST.title}\n${HOST}/${REPO}`)
  await act(async () => pill.click())
  expect(openCenterTab.mock.calls).toEqual([[{ kind: "change-request", host: HOST, repo: REPO, number: REQUEST.number }, { focus: true }]])
})

test("the sessions at work in a branch's checkout mark its commit in their sidebar state, the branch row sums up its own checkout's, and a click opens one in a tab of its own", async () => {
  const tree = (id: string, root: string, branch: string) => ({ id, root, branch, main: id === "w1", sessions: [] })
  const session = (id: string, cwd: string) => ({ id, cwd, title: `Session ${id}`, name: id })
  const known = { working: session("working", "/repo/src"), done: session("done", "/wt/feature"), idle: session("idle", "/repo") }
  const open = mock((_session: object, _placement?: unknown) => {})
  await mount(WORKTREE_FILES, GRAPH, DETAIL, {}, {}, store => {
    store.setState({
      projectTree: [{ id: "p", root: "/repo", name: "repo", worktrees: [tree("w1", "/repo", "main"), tree("w2", "/wt/feature", FEATURE)], sessions: [] }],
      known,
      statuses: Object.fromEntries((["working", "idle"] as const).map(id => [id, { session: id, state: id, holder: "server" as const, subagents: [], more: 0 }])),
      unseenSessions: { done: true },
      open,
    })
  })

  const marks = (name: string) => [...row(name).querySelectorAll<HTMLButtonElement>('[data-testid="graph-session"]')]
  expect(marks(MERGE).map(mark => mark.dataset.attention)).toEqual(["working"])
  expect(marks(FEATURE_WORK).map(mark => mark.title)).toEqual(["Session done\nDone"])
  const branchRow = document.querySelector('[aria-label="Branch main, switch branch"]')!.parentElement!
  expect(branchRow.querySelector<HTMLElement>('[data-testid="activity"]')?.dataset.attention).toBe("working")
  await act(async () => marks(MERGE)[0]!.click())
  expect(open.mock.calls).toEqual([[known.working, "tab"]])
})

test("several sessions at work on a commit's branches stack, and fan out into a mark each that opens its session", async () => {
  const known = Object.fromEntries(["a", "b", "c", "d"].map(id => [id, { id, cwd: "/repo", title: `Session ${id}`, name: id }]))
  const open = mock((_session: object, _placement?: unknown) => {})
  await mount(WORKTREE_FILES, GRAPH, DETAIL, {}, {}, store => {
    store.setState({
      projectTree: [{ id: "p", root: "/repo", name: "repo", worktrees: [{ id: "w1", root: "/repo", branch: "main", main: true, sessions: [] }], sessions: [] }],
      known,
      statuses: Object.fromEntries(Object.keys(known).map(id => [id, { session: id, state: "working" as const, holder: "server" as const, subagents: [], more: 0 }])),
      open,
    })
  })

  const marks = () => [...row(MERGE).querySelectorAll<HTMLButtonElement>('[data-testid="graph-session"]')]
  const stack = row(MERGE).querySelector<HTMLButtonElement>('[data-shape="dot"] .badge-stack-pile')!
  expect(marks()).toEqual([])
  expect(stack.textContent).toBe("+1")
  await act(async () => stack.click())
  expect(marks().map(mark => mark.dataset.attention)).toEqual(["working", "working", "working", "working"])
  const last = marks().at(-1)!
  await act(async () => last.click())

  expect(open.mock.calls).toEqual([[known[last.title.split("\n")[0]!.replace("Session ", "")], "tab"]])
})

const ORIGIN = { session: "s1", title: "Fix the login flow", cwd: "/repo" }

test("a commit a session made shows a chip that opens the session in a tab of its own, beside its author in the hover card", async () => {
  const open = mock((_session: object, _placement?: unknown) => {})
  await mount(WORKTREE_FILES, { ...GRAPH, origins: { c2: ORIGIN } }, DETAIL, {}, {}, store => store.setState({ open }))

  const chip = (name: string) => row(name).querySelector<HTMLButtonElement>('[data-testid="commit-origin"]')
  expect(chip("feature work")).toBeNull()
  expect(chip(MERGE)!.title).toBe(`Made in ${ORIGIN.title}`)
  await act(async () => chip(MERGE)!.click())
  expect(open.mock.calls).toEqual([[{ id: ORIGIN.session, title: ORIGIN.title, cwd: ORIGIN.cwd }, "tab"]])
})

const LINKED_NODE = testNodeId("linked_node")
test.each([
  ["a terminal of another machine", { node: LINKED_NODE, instance: "i1", originsFromHub: false }, { node: LINKED_NODE, instance: "i1" }],
  ["a terminal of the hub's machine", { node: LINKED_NODE, instance: "i1", originsFromHub: true }, {}],
  ["the hub", { node: undefined, instance: undefined, originsFromHub: false }, {}],
])("a session named for a worktree %s serves opens there", (_, client, where) => {
  expect(originTarget(ORIGIN, client)).toEqual({ id: ORIGIN.session, title: ORIGIN.title, cwd: ORIGIN.cwd, ...where })
})

test("a shallow history ends in a dashed lane and a notice that fetches more of it, or all of it", async () => {
  const { client } = await mount(WORKTREE_FILES, SHALLOW)
  const button = (label: string) => [...document.querySelectorAll<HTMLButtonElement>('[role="note"] button')].find(element => element.textContent === label)!

  expect(document.querySelector('[role="note"]')!.textContent).toContain(SHALLOW_NOTICE)
  expect(row("feature work").querySelector("path[stroke-dasharray]")).not.toBeNull()
  await act(async () => button("Fetch More").click())
  await act(async () => button("Fetch All").click())

  expect(client.fetchRemote.mock.calls).toEqual([[{ deepen: FETCH_MORE_COMMITS }], [{ unshallow: true }]])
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

const menuItem = (label: string) => [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(element => element.textContent === label)!
const rightClick = (target: Element) => act(async () => { target.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, clientX: 1, clientY: 1 })) })
const shownTab = (store: AppStore, kind: string) => Object.values(store.getState().center.tabs).find(tab => tab.kind === kind)
const A_AT_F1 = { worktree: WORKTREE, rev: "f1", revLabel: "f1", path: "src/a.ts", kind: "file" as const }

test("a commit file selected for compare opens as the old side of a diff with the file at another commit", async () => {
  const { store } = await mount(WORKTREE_FILES, GRAPH, DETAIL, {}, {}, app => app.getState().setCompareSelection(A_AT_F1))
  await act(async () => row(MERGE).click())
  await rightClick(row("src/a.ts, M"))

  await act(async () => menuItem(COMPARE_TITLES.withSelected).click())

  expect(shownTab(store, "diff")).toEqual({ kind: "diff", ...WORKTREE, path: "src/a.ts", target: "compare", base: "f1", revision: "c2", label: "a.ts (f1) ↔ a.ts (c2)" })
  await rightClick(row("src/a.ts, M"))
  await act(async () => menuItem(COMPARE_TITLES.select).click())
  expect(store.getState().compareSelection).toMatchObject({ rev: "c2", path: "src/a.ts", kind: "file" })
})

test("a commit selected for compare opens a compare tab with the commit compared, and a file selected leaves it off", async () => {
  const { store } = await mount()
  await rightClick(row(FEATURE_WORK))
  await act(async () => menuItem(COMPARE_TITLES.select).click())
  await rightClick(row(MERGE))
  await act(async () => menuItem(COMPARE_TITLES.withSelected).click())
  expect(shownTab(store, "compare")).toMatchObject({ base: { rev: "f1" }, head: { rev: "c2" } })

  await act(async () => store.getState().setCompareSelection(A_AT_F1))
  await rightClick(row(MERGE))
  expect(menuItem(COMPARE_TITLES.withSelected).hasAttribute("data-disabled")).toBe(true)
  expect(document.querySelector('[role="menu"]')!.textContent).toContain(SELECT_A_FOLDER)
})

test("a ref selected for compare by its full name opens a compare tab with another ref compared", async () => {
  const { store } = await mount()
  await act(async () => { row(FEATURE_WORK).querySelector(FEATURE_LABEL)!.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true })) })
  await act(async () => menuItem(COMPARE_TITLES.select).click())
  expect(store.getState().compareSelection).toMatchObject({ rev: FULL_FEATURE, path: "", kind: "folder", label: FEATURE })

  await act(async () => { row(MERGE).querySelector(MAIN_LABEL)!.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true })) })
  await act(async () => menuItem("main").click())
  await act(async () => menuItem(COMPARE_TITLES.withSelected).click())

  expect(shownTab(store, "compare")).toEqual({ kind: "compare", ...WORKTREE, base: { rev: FULL_FEATURE }, head: { rev: FULL_MAIN }, direct: true })
})

const openRefMenu = (name: string, label: string) => act(async () => { row(name).querySelector(label)!.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true })) })

test("a ref compares with the checked-out branch, which itself cannot, and Compare with asks for the base", async () => {
  const { store } = await mount()
  await openRefMenu(FEATURE_WORK, FEATURE_LABEL)
  await act(async () => menuItem(COMPARE_WITH_CURRENT).click())
  expect(shownTab(store, "compare")).toEqual({ kind: "compare", ...WORKTREE, base: { rev: FULL_MAIN }, head: { rev: FULL_FEATURE } })

  await openRefMenu(FEATURE_WORK, FEATURE_LABEL)
  await act(async () => menuItem(COMPARE_WITH).click())
  expect(store.getState().comparingRevision).toEqual({ worktree: WORKTREE, rev: FULL_FEATURE, revLabel: FEATURE, path: "", kind: "folder" })

  await openRefMenu(MERGE, MAIN_LABEL)
  await act(async () => menuItem("main").click())
  expect(menuItem(COMPARE_WITH_CURRENT).hasAttribute("data-disabled")).toBe(true)
})

test.each<[string, object]>([
  [COMPARE_WITH_HEAD, { rev: HEAD }],
  [COMPARE_WITH_WORKING_TREE, {}],
])("%s on a commit compares what changed since it, directly", async (label, head) => {
  const { store } = await mount()
  await rightClick(row(FEATURE_WORK))
  await act(async () => menuItem(label).click())

  expect(shownTab(store, "compare")).toEqual({ kind: "compare", ...WORKTREE, base: { rev: "f1" }, head, direct: true })
})

test.each<[string, object, object]>([
  ["Outgoing Changes", { rev: UPSTREAM.name }, { rev: "main" }],
  ["Incoming Changes (origin/main)", { rev: "main" }, { rev: UPSTREAM.name }],
])("Open Comparison on %s compares the branch and its upstream", async (name, base, head) => {
  const { store } = await mount()
  await rightClick(row(name))
  await act(async () => menuItem(OPEN_COMPARISON).click())

  expect(shownTab(store, "compare")).toEqual({ kind: "compare", ...WORKTREE, base, head })
})

const dialogButton = (label: string) => [...document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')].find(element => element.textContent === label)!

test("a commit's ref labels mount no menu until one is asked for", async () => {
  await mount()

  expect(row(MERGE).querySelector('[aria-haspopup="menu"]')).toBeNull()
})

const MERGE_REFS = stackLabel(["main", "v2", "v2.1"], REFS_NOUN)
const refStack = () => row(MERGE).querySelector<HTMLButtonElement>(`button[aria-label="${MERGE_REFS}"]`)!
const fannedRef = (name: string) => [...row(MERGE).querySelectorAll<HTMLButtonElement>(`[role="group"][aria-label="${MERGE_REFS}"] button`)].find(button => button.textContent === name)!

test("a commit's refs stack, a click fans them out, and a fanned tag's Delete Tag deletes it once confirmed", async () => {
  const { client } = await mount()

  await act(async () => refStack().click())
  expect(row(MERGE).getAttribute("aria-expanded")).toBe("false")
  expect(refStack().getAttribute("aria-expanded")).toBe("true")
  await act(async () => fannedRef("v2.1").click())
  expect(document.querySelector('[role="menu"]')!.textContent).toContain("v2.1")
  expect(document.querySelector('[role="menu"] [aria-haspopup="menu"]')).toBeNull()
  expect(menuItem("Checkout (Detached)…")).toBeDefined()
  await act(async () => menuItem("Delete Tag…").click())
  await act(async () => dialogButton("Delete Tag").click())

  expect(client.deleteTag).toHaveBeenCalledWith("v2.1")
})

test("a right-click on a commit's refs lists every one, and the checked-out branch can be neither checked out nor deleted from its menu", async () => {
  await mount()
  await act(async () => { row(MERGE).querySelector(MAIN_LABEL)!.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true })) })
  expect([...document.querySelectorAll('[role="menu"] [aria-haspopup="menu"]')].map(trigger => trigger.textContent)).toEqual(["main", "v2", "v2.1"])
  await act(async () => menuItem("main").click())

  expect(menuItem("Checkout").hasAttribute("data-disabled")).toBe(true)
  expect(menuItem("Delete Branch…").hasAttribute("data-disabled")).toBe(true)
})

test("deleting a branch with unmerged commits asks again before forcing it", async () => {
  const { client } = await mount()
  await act(async () => { row("feature work").querySelector(FEATURE_LABEL)!.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true })) })
  expect(document.querySelector('[role="menu"]')!.textContent).toContain(FEATURE)

  await act(async () => menuItem("Delete Branch…").click())
  await act(async () => dialogButton("Delete Branch").click())
  expect(document.querySelector('[role="dialog"]')!.textContent).toContain(`Force delete branch ${FEATURE}?`)
  await act(async () => dialogButton("Force Delete").click())

  expect(client.deleteBranch.mock.calls).toEqual([[FEATURE, false], [FEATURE, true]])
  expect(document.querySelector('[role="dialog"]')).toBeNull()
})

const REMOTE_FEATURE = `origin/${FEATURE}`
/** The graph with `feature`'s commit named only by its remote branch. */
const REMOTE_GRAPH: GitGraph = { ...GRAPH, commits: [GRAPH.commits[0]!, { ...GRAPH.commits[1]!, refs: [{ kind: "remote", name: REMOTE_FEATURE }] }] }
const remoteFeature = (upstream: { ahead: number; behind: number } | null) => ({
  branch_states: { ...BRANCH_STATES, branches: [{ name: FEATURE, kind: "branch" as const, upstream: upstream && { name: REMOTE_FEATURE, ...upstream }, base: null }] },
})
const openRemoteMenu = () => act(async () => { row("feature work").querySelector(`[title="${REMOTE_FEATURE}"]`)!.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true })) })

test("a remote branch's menu fetches its remote, and deletes it on the remote once confirmed", async () => {
  const { client } = await mount(WORKTREE_FILES, REMOTE_GRAPH)
  await openRemoteMenu()
  await act(async () => menuItem("Fetch origin").click())
  expect(client.fetchRemote.mock.calls).toEqual([[{ remote: "origin" }]])

  await openRemoteMenu()
  await act(async () => menuItem("Delete Remote Branch…").click())
  expect(document.querySelector('[role="dialog"]')!.textContent).toContain(`${FEATURE} is deleted on origin, for everyone who fetches from it`)
  await act(async () => dialogButton("Delete Remote Branch").click())
  expect(client.deleteRemoteBranch.mock.calls).toEqual([[REMOTE_FEATURE]])
})

test.each<[string, { ahead: number; behind: number } | null, string | null, string[]]>([
  ["a local branch that tracks it and is behind fast-forwards", { ahead: 0, behind: 2 }, "Fast-forward and Switch", ["fastForwardSwitch"]],
  ["a local branch that is behind can still switch as it is", { ahead: 0, behind: 2 }, "Switch Only", ["switchBranch"]],
  ["a local branch that diverged only switches as it is", { ahead: 1, behind: 2 }, "Switch Only", ["switchBranch"]],
  ["a local branch level with it switches at once", { ahead: 0, behind: 0 }, null, ["switchBranch"]],
  ["no local branch switches at once", null, null, ["switchBranch"]],
])("checking out a remote branch: %s", async (_, upstream, choice, called) => {
  const { client } = await mount(WORKTREE_FILES, REMOTE_GRAPH, DETAIL, remoteFeature(upstream))
  await openRemoteMenu()
  await act(async () => menuItem("Checkout").click())
  if (choice) {
    const buttons = [...document.querySelectorAll('[role="dialog"] button')].map(button => button.textContent)
    expect(buttons.includes("Fast-forward and Switch")).toBe(upstream!.ahead === 0)
    await act(async () => dialogButton(choice).click())
  }

  const calls = { switchBranch: client.switchBranch.mock.calls, fastForwardSwitch: client.fastForwardSwitch.mock.calls }
  expect(Object.entries(calls).filter(([, made]) => made.length > 0).map(([name, made]) => [name, made])).toEqual(called.map(name => [name, [[REMOTE_FEATURE]]]))
})

test("with more than one remote, Fetch offers every remote and each one", async () => {
  const { client } = await mount(WORKTREE_FILES, GRAPH, DETAIL, { remote_names: ["origin", "upstream"] })
  const openSync = () => act(async () => { document.querySelector(`[aria-label="${SYNC}"]`)!.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0, pointerType: "mouse" })) })
  await openSync()
  await act(async () => menuItem("Fetch All Remotes").click())
  await openSync()
  await act(async () => menuItem("Fetch upstream").click())

  expect(client.fetchRemote.mock.calls).toEqual([[{ all: true }], [{ remote: "upstream" }]])
})

test("Copy Tag offers each of a commit's tags", async () => {
  const copied: string[] = []
  const clipboard = Object.getOwnPropertyDescriptor(navigator, "clipboard")
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText: async (text: string) => void copied.push(text) } })
  try {
    await mount()
    await act(async () => { row(MERGE).dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, clientX: 1, clientY: 1 })) })
    await act(async () => menuItem("Copy Tag").click())
    await act(async () => menuItem("v2.1").click())
  } finally {
    if (clipboard) Object.defineProperty(navigator, "clipboard", clipboard)
    else delete (navigator as { clipboard?: Clipboard }).clipboard
  }

  expect(copied).toEqual(["v2.1"])
})

test("a commit's menu opens its tab, and its page on the code host once the commit says where that is", async () => {
  const opened = spyOn(window, "open").mockImplementation(() => null)
  try {
    const { store } = await mount()
    const menu = () => act(async () => { row(MERGE).dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, clientX: 1, clientY: 1 })) })
    await menu()
    expect(menuItem(OPEN_ON_HOST)).toBeUndefined()
    await act(async () => menuItem("Open Changes").click())
    const commit = { kind: "commit" as const, ...WORKTREE, id: "c2" }
    expect(store.getState().center.tabs[tabId(commit)]).toEqual(commit)

    unmountAll()
    await mount(WORKTREE_FILES, GRAPH, { ...DETAIL, web_url: `${COMMITS_PAGE}c2` })
    await menu()
    await act(async () => menuItem(OPEN_ON_HOST).click())
    expect(opened).toHaveBeenCalledWith(`${COMMITS_PAGE}c2`, "_blank", "noopener")
  } finally { opened.mockRestore() }
})

const FEATURE_WORK = "feature work"
const shown = (name: string) => ({ current: row(name).getAttribute("aria-current"), expanded: row(name).getAttribute("aria-expanded") })
const commitTabId = (id: string) => tabId({ kind: "commit", ...WORKTREE, id })

test("the shown commit tab's commit is highlighted and lists its files, without taking focus", async () => {
  const { store } = await mount()
  await act(async () => store.getState().openCommit(WORKTREE, "c2"))

  expect(shown(MERGE)).toEqual({ current: "true", expanded: "true" })
  expect(row("src/a.ts, M")).toBeDefined()
  expect(shown(FEATURE_WORK).current).toBeNull()
  expect(row(MERGE).closest('[role="tree"]')!.contains(document.activeElement)).toBe(false)
})

test("stepping to another commit closes the one the graph opened for the last", async () => {
  const { store } = await mount()
  await act(async () => store.getState().openCommit(WORKTREE, "c2"))
  await act(async () => store.getState().replaceCenterTab(commitTabId("c2"), { kind: "commit", ...WORKTREE, id: "f1" }))

  expect(shown(MERGE)).toEqual({ current: null, expanded: "false" })
  expect(shown(FEATURE_WORK)).toEqual({ current: "true", expanded: "true" })
})

test.each([
  ["opened by a click", async () => { await act(async () => row(MERGE).click()) }, async () => undefined],
  ["closed and opened again by clicks", async () => undefined, async () => { await act(async () => row(MERGE).click()); await act(async () => row(MERGE).click()) }],
])("a commit %s stays open when another commit shows", async (_name, before, after) => {
  const { store } = await mount()
  await before()
  await act(async () => store.getState().openCommit(WORKTREE, "c2"))
  await after()
  await act(async () => store.getState().openCommit(WORKTREE, "f1"))

  expect(shown(MERGE)).toEqual({ current: null, expanded: "true" })
  expect(shown(FEATURE_WORK)).toEqual({ current: "true", expanded: "true" })
})

test("opening a file from the shown commit keeps the commit open, and showing the commit again keeps it so", async () => {
  const { store } = await mount()
  await act(async () => store.getState().openCommit(WORKTREE, "c2"))
  await act(async () => row("src/a.ts, M").click())

  expect(shown(MERGE)).toEqual({ current: null, expanded: "true" })
  await act(async () => store.getState().focusCenterTab(commitTabId("c2")))
  expect(shown(MERGE)).toEqual({ current: "true", expanded: "true" })
})

/** Pages of `PAGE` commits named by their place in the history, `pages` of them in all. */
const pagedGraph = (pages: number) => ({ offset = 0 }: GraphQuery): GitGraph => {
  const ids = Array.from({ length: PAGE }, (_, index) => `p${offset + index}`)
  return {
    ...GRAPH,
    commits: ids.map(id => ({ ...COMMIT, id, summary: `commit ${id}`, parents: [], refs: [] })),
    next: offset + PAGE < pages * PAGE ? offset + PAGE : null,
    layout: { rows: ids.map(id => ({ id, kind: "node", column: 0, color: "current", input: [], output: [] })), max_lanes: 1 },
    upstream: null,
  }
}

/** Lets the graph read pages until it reads no more. */
async function settle(client: { graph: { mock: { calls: unknown[] } } }) {
  for (let before = -1; before !== client.graph.mock.calls.length;) {
    before = client.graph.mock.calls.length
    await act(async () => { await Bun.sleep(0) })
  }
}

const openSourceMenu = () => act(async () => {
  document.querySelector('[aria-label="Graph source"]')!.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0, pointerType: "mouse" }))
})
const menuChoice = (label: string) => [...document.querySelectorAll<HTMLElement>('[role="menuitemradio"], [role="menuitemcheckbox"], [role="menuitem"]')].find(element => element.textContent === label)!
const lastSource = (client: { graph: { mock: { calls: [GraphQuery][] } } }) => {
  const { offset: _, limit: __, ...source } = client.graph.mock.calls.at(-1)![0]
  return source
}

test("the source menu's choice holds for the worktree, and Remotes hides a remote's branches from All Branches", async () => {
  const { client } = await mount()
  await openSourceMenu()
  await act(async () => menuChoice("Local + Upstreams").click())
  expect(lastSource(client)).toEqual({ source: "tracked" })

  await openSourceMenu()
  expect(menuChoice("Remotes").hasAttribute("data-disabled")).toBe(true)
  await act(async () => menuChoice("All Branches").click())
  await openSourceMenu()
  await act(async () => menuChoice("Remotes").click())
  await act(async () => menuChoice("origin").click())
  expect(lastSource(client)).toEqual({ source: "all", hide_remotes: ["origin"] })

  unmountAll()
  const { client: again } = await mount()
  expect(lastSource(again)).toEqual({ source: "all", hide_remotes: ["origin"] })
})

test("the Branch menu groups the branches under Local and each remote", async () => {
  await mount()
  await openSourceMenu()
  await act(async () => menuChoice("Branch").click())

  const groups = [...document.querySelectorAll('[role="menu"] [role="group"][aria-label]')].map(group => [group.getAttribute("aria-label"), [...group.querySelectorAll('[role="menuitemradio"]')].map(item => item.textContent)])
  expect(groups).toEqual([["Local", ["main", FEATURE]], ["origin", [UPSTREAM.name]]])
})

test("the Branch menu's filter has the focus, keeps the branches that match, and Enter shows the first", async () => {
  const { client } = await mount()
  await openSourceMenu()
  await act(async () => menuChoice("Branch").click())
  const filter = document.querySelector<HTMLInputElement>(`input[aria-label="${BRANCH_FILTER}"]`)!
  const filterBy = (text: string) => act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(filter, text)
    filter.dispatchEvent(new Event("input", { bubbles: true }))
  })
  const shown = () => [...document.querySelectorAll('[role="menu"] [role="group"][aria-label] [role="menuitemradio"]')].map(item => item.textContent)
  expect(document.activeElement).toBe(filter)

  await filterBy("nothing like it")
  expect(document.body.textContent).toContain(NO_BRANCH_MATCHES)
  await filterBy(FEATURE.slice(0, 4).toUpperCase())
  expect(shown()).toEqual([FEATURE])
  await act(async () => { filter.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })) })

  expect(lastSource(client)).toEqual({ source: "ref", ref: FEATURE })
})

test("a stored branch that is gone falls back to Auto", async () => {
  localStorage.setItem(GRAPH_SOURCE_KEY, JSON.stringify([[worktreeKey(WORKTREE), { source: "ref", ref: "gone" }]]))
  const { client } = await mount()
  expect(lastSource(client)).toEqual(AUTO_SOURCE)
})

const sources = (client: { graph: { mock: { calls: [GraphQuery][] } } }) => new Set(client.graph.mock.calls.map(([query]) => query.source))

test("a commit past the pages read is read for in the graph's own source, then opened", async () => {
  const { client, store } = await mount(WORKTREE_FILES, pagedGraph(3))
  await settle(client)
  const target = `p${PAGE * 2 + PAGE / 2}`

  await act(async () => store.getState().openCommit(WORKTREE, target))
  await settle(client)

  expect(client.commitDetail.mock.calls).toEqual([[target]])
  expect(sources(client)).toEqual(new Set([AUTO_SOURCE.source]))
})

test(`a commit missing from the graph's source stops the search after ${MAX_SEEK_PAGES} pages`, async () => {
  const { client, store } = await mount(WORKTREE_FILES, pagedGraph(MAX_SEEK_PAGES * 2))
  await settle(client)
  const before = client.graph.mock.calls.length

  await act(async () => store.getState().openCommit(WORKTREE, "missing"))
  await settle(client)

  expect(client.graph.mock.calls.length - before).toBe(MAX_SEEK_PAGES)
  expect(sources(client)).toEqual(new Set([AUTO_SOURCE.source]))
})

const cards = () => [...document.querySelectorAll<HTMLElement>('[data-slot="hover-card-content"]')]
const hoverRow = (name: string) => act(async () => {
  row(name).dispatchEvent(new PointerEvent("pointerover", { bubbles: true, pointerType: "mouse" }))
  jest.advanceTimersByTime(HOVER_DELAY_MS)
})
const cardButton = (label: string) => [...cards()[0]!.querySelectorAll("button")].find(button => button.textContent === label)!

test.each([
  ["View Commit in its hover card", async () => { await hoverRow(MERGE); await act(async () => cardButton("View Commit").click()) }],
  ["the short hash in its hover card", async () => { await hoverRow(MERGE); await act(async () => cardButton("c2").click()) }],
  ["a double-click on its row", async () => { await act(async () => { row(MERGE).dispatchEvent(new MouseEvent("dblclick", { bubbles: true })) }) }],
])("%s opens the commit in a tab", async (_name, open) => {
  jest.useFakeTimers()
  try {
    const { store } = await mount()
    await open()

    const commit = { kind: "commit" as const, ...WORKTREE, id: "c2" }
    expect(store.getState().center.tabs[tabId(commit)]).toEqual(commit)
    expect(cards()).toEqual([])
  } finally {
    jest.useRealTimers()
  }
})

test("one commit's hover card shows at a time, and leaving the graph or the window closes it", async () => {
  jest.useFakeTimers()
  try {
    await mount()
    const texts = () => cards().map(card => card.textContent)

    await hoverRow(MERGE)
    expect(texts()).toEqual([expect.stringContaining(MERGE)])
    await hoverRow(FEATURE_WORK)
    expect(texts()).toEqual([expect.stringContaining(FEATURE_WORK)])

    const list = row(MERGE).closest<HTMLElement>(".overflow-auto")!
    await act(async () => { list.dispatchEvent(new PointerEvent("pointerout", { bubbles: true, pointerType: "mouse", relatedTarget: document.body })) })
    expect(cards()).toEqual([])

    await hoverRow(MERGE)
    expect(cards()).toHaveLength(1)
    await act(async () => { window.dispatchEvent(new Event("blur")) })
    expect(cards()).toEqual([])
  } finally {
    jest.useRealTimers()
  }
})
