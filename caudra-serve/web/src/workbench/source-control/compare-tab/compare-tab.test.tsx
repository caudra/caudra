import { afterEach, beforeEach, expect, jest, mock, spyOn, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { tabId, worktreeKey, type CompareSide, type WorktreeTab } from "@/center/model"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { EVENTS_PATH } from "@/events/stream"
import { SELF_NODE } from "@/lib/node"
import { randomId } from "@/lib/random-id"
import { appRouter } from "#web/router"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import { WORKING_TREE } from "@/workbench/compare"
import { MERGE_CONFLICTS, WorkbenchError } from "@/workbench/client"
import { compareSchema, mergeabilitySchema, type Comparison, type CompareQuery, type DiffQuery, type GitRefs, type GitStatus, type Mergeability, type MergeRequest } from "@/workbench/schema"
import { publishWorkbench, retractWorkbench, type HostedWorkbench } from "../../editors"
import { CONNECTION, DESCRIPTOR, HOST, REPO } from "#web/integrations/testing"
import { Listings } from "../../listings"
import compareFixture from "../../fixtures/compare.json"
import mergeFixture from "../../fixtures/merge.json"
import { CHECKING, COMMIT_TO_CHECK, PREVIEW_CONFLICT, STILL_CHECKING } from "./banner"
import CompareTab, { DIRECT, NO_FILES, NO_MERGE_BASE, OPEN_COMMIT, REFRESH, SINCE_MERGE_BASE, SWAP, SWITCH_TO_DIRECT } from "."
import { MERGE, MERGE_OPTIONS, STRATEGIES, SWITCH, UNCOMMITTED } from "./merge"
import { RECHECK_MS, WORKING_REREAD_MS } from "./use-compare"
import { unpublishedBranch } from "#web/integrations/change-requests/create"
import { requestNames } from "#web/integrations/change-requests/naming"

const WORKTREE = { node: SELF_NODE, worktree: "w1" }
const KEY = worktreeKey(WORKTREE)
const BRANCHES = compareSchema.parse(compareFixture.branches)
const WORKING = compareSchema.parse(compareFixture.working)
const MERGES = Object.fromEntries(Object.entries(mergeFixture.mergeability).map(([state, answer]) => [state, mergeabilitySchema.parse(answer)])) as Record<Mergeability["state"], Mergeability>
const BASE_ID = BRANCHES.base!.id
const HEAD_ID = BRANCHES.head!.id
const MAIN: CompareSide = { rev: "main" }
const FEATURE: CompareSide = { rev: "feature" }
const TAG = "v1"
const FULL_TAG = `refs/tags/${TAG}`
const FULL_MAIN = "refs/heads/main"
const REFS: GitRefs = {
  branches: [{ name: "main", target: BASE_ID }, { name: "feature", target: HEAD_ID }], remotes: [], tags: [{ name: TAG, target: BASE_ID }],
  current: "main", upstream: null, remote_names: [], branch_states: { default: null, branches: [] }, fetched_at: null,
}
const RENAME_TITLE = "left/shared.txt → right/shared.txt"
const CONFLICT_PATH = "hello.txt"
const AHEAD = "1 ahead"
const COMMAND = { stdout: "", stderr: "", truncated: false }
const STALE = "HEAD moved since this merge was prepared; refresh and try again"
const STOPPED = "The merge stopped on conflicts; resolve them in Merge Changes, then commit"
const CONFLICTED: GitStatus = { branch: "main", conflicts: [{ path: CONFLICT_PATH, status: "!" }], staged: [], unstaged: [], untracked: [], truncated: false, operation: "merge" }
const ON_REMOTE: GitStatus = { branch: "feature", conflicts: [], staged: [], unstaged: [], untracked: [], truncated: false, operation: null, remote: { host: HOST, path: REPO } }
const EDITED: GitStatus = { ...ON_REMOTE, unstaged: [{ path: CONFLICT_PATH, status: "M" }] }
const ORIGIN = { name: "origin", host: HOST, path: REPO }
const FORK = { name: "fork", host: HOST, path: `${REPO}-fork` }
const CAPPED = 1001
const CAPPED_COUNT = "1000+"
const NO_HISTORY = "No history to prefill from"
const CREATE_REQUEST = `Create ${DESCRIPTOR.capabilities.change_request_noun}`
const WIDTH = 400
const FAR_BELOW = 10_000

type CompareTabState = Extract<WorktreeTab, { kind: "compare" }>

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}
globalThis.IS_REACT_ACT_ENVIRONMENT = true

/** Reports every element it watches as near when `nearAll` asks. */
class FakeObserver {
  static live = new Set<FakeObserver>()
  targets: Element[] = []
  callback: IntersectionObserverCallback
  constructor(callback: IntersectionObserverCallback) {
    this.callback = callback
    FakeObserver.live.add(this)
  }
  observe(target: Element) { this.targets.push(target) }
  disconnect() { FakeObserver.live.delete(this) }
}
const native = globalThis.IntersectionObserver
const mounted: Root[] = []

beforeEach(() => {
  FakeObserver.live.clear()
  globalThis.IntersectionObserver = FakeObserver as unknown as typeof IntersectionObserver
})
afterEach(() => {
  jest.useRealTimers()
  mock.restore()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  retractWorkbench(KEY)
  document.body.replaceChildren()
  globalThis.IntersectionObserver = native
})

const nearAll = () => act(async () => {
  for (const observer of [...FakeObserver.live]) observer.callback(observer.targets.map(target => ({ target, isIntersecting: true }) as IntersectionObserverEntry), observer as unknown as IntersectionObserver)
})

function onlineStore(): AppStore {
  const store = createAppStore({
    fetch: async (path) => (path === EVENTS_PATH ? new Promise<Response>(() => undefined) : Response.json([])),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: randomId,
    setTimeout: () => () => undefined,
  })
  store.setState({ connection: "online" })
  return store
}

type Mount = {
  base?: CompareSide; head?: CompareSide; direct?: boolean; comparison?: Comparison; merges?: (Mergeability | Promise<Mergeability>)[]; current?: string; merge?: () => Promise<typeof COMMAND>
  remote?: boolean; connected?: boolean; status?: GitStatus; refs?: Partial<GitRefs>; remotes?: { name: string; host: string; path: string }[]
}

/** Opens a compare tab over a client that answers `comparison`, and each
 * mergeability check with the next of `merges`, the last one from then on.
 * With `remote`, the worktree's remote is on `HOST`, which `connected` connects.
 * `move` says the working tree changed. */
async function mount({ base = MAIN, head = FEATURE, direct, comparison = BRANCHES, merges = [MERGES.clean], current = "main", merge = async () => COMMAND, remote = false, connected = false, status, refs, remotes }: Mount = {}) {
  const store = onlineStore()
  if (connected) store.setState({ integrations: { integrations: [DESCRIPTOR], connections: [CONNECTION] } })
  store.getState().openCompare(WORKTREE, base, head, { direct })
  const tab: CompareTabState = { kind: "compare", ...WORKTREE, base, head, ...direct ? { direct: true as const } : {} }
  const client = {
    worktreeId: WORKTREE.worktree,
    compare: mock(async (_query: CompareQuery) => comparison),
    mergeability: mock(async (_base: string, _head: string) => merges[Math.min(client.mergeability.mock.calls.length, merges.length) - 1]!),
    refs: mock(async () => ({ ...REFS, ...refs, current })),
    merge: mock((_request: MergeRequest) => merge()),
    status: mock(async () => CONFLICTED),
    switchBranch: mock(async (_branch: string) => COMMAND),
    diff: mock(async (query: DiffQuery) => ({ value: { path: query.path, old: "same\n", new: "same\n", binary: false, structure: null }, etag: "" })),
    graph: mock(async () => { throw new Error(NO_HISTORY) }),
    templates: mock(async () => ({ items: [] })),
  }
  const workbench = { status: status ?? (remote ? ON_REMOTE : null), listings: new Listings({ "": { entries: [], truncated: false } }), loadChildren: async () => undefined, documents: {}, batch: { sequence: 0, moved: 0, paths: new Set(), git: false, all: false }, settle: async () => undefined }
  const worktree = { id: "w1", root: "/repo", branch: current, main: true, sessions: [], remotes }
  publishWorkbench(KEY, { worktree, client, workbench } as unknown as HostedWorkbench)
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
  await router.load()
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}><TooltipProvider><CompareTab id={tabId(tab)} tab={tab} /></TooltipProvider></StoreContext.Provider>
    </RouterContextProvider>
  ))
  const move = () => act(async () => {
    workbench.batch = { ...workbench.batch, sequence: workbench.batch.sequence + 1 }
    publishWorkbench(KEY, { worktree, client, workbench: { ...workbench } } as unknown as HostedWorkbench)
  })
  return { store, client, router, move }
}

const button = (label: string, within: ParentNode = document) => [...within.querySelectorAll<HTMLButtonElement>("button")].find(element => element.textContent === label || element.getAttribute("aria-label") === label)!
const click = (element: HTMLElement) => act(async () => element.click())
const banner = () => document.querySelector<HTMLElement>('section[aria-label="Mergeability"]')
const bannerText = () => banner()?.querySelector('[role="status"]')?.textContent
const shownCompare = (store: AppStore) => Object.values(store.getState().center.tabs).find(tab => tab.kind === "compare")
const section = (title: string) => document.querySelector<HTMLElement>(`section[aria-label="${title}"]`)!
const confirm = () => act(async () => document.querySelector<HTMLFormElement>('[role="dialog"] form')!.requestSubmit())
const menu = (label: string) => act(async () => button(label).dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0 })))
const menuItem = (label: string) => [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(item => item.textContent === label)!
const choose = (item: HTMLElement) => act(async () => item.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, key: "Enter" })))
const option = (label: string) => [...document.querySelectorAll<HTMLElement>('[role="option"]')].find(element => element.textContent?.startsWith(label))!

test("the header names each side with its short commit, and says how far they went apart", async () => {
  const { client } = await mount()

  expect(button("Base: main").textContent).toContain(BASE_ID.slice(0, 7))
  expect(button("Head: feature").textContent).toContain(HEAD_ID.slice(0, 7))
  expect(document.body.textContent).toContain(AHEAD)
  expect(client.compare.mock.calls.map(([query]) => query)).toEqual([{ base: "main", head: "feature", direct: false }])
})

test.each<[string, string, string, CompareSide, string]>([
  ["a tag on the base, by its full name", "Base: main", TAG, { rev: FULL_TAG }, "base"],
  ["the working tree as the head", "Head: feature", WORKING_TREE, {}, "head"],
])("picking %s puts it on that side", async (_, side, label, picked, role) => {
  const { store } = await mount()
  await click(button(side))
  await click(option(label))

  expect(shownCompare(store)).toEqual({ kind: "compare", ...WORKTREE, base: role === "base" ? picked : MAIN, head: role === "head" ? picked : FEATURE })
})

test("a side held by its full ref name is labelled by its short one", async () => {
  await mount({ base: { rev: FULL_MAIN } })

  expect(button("Base: main")).toBeDefined()
})

test("counts past the cap say where counting stopped", async () => {
  await mount({ comparison: { ...BRANCHES, ahead: CAPPED, behind: CAPPED } })

  expect(document.body.textContent).toContain(`${CAPPED_COUNT} ahead, ${CAPPED_COUNT} behind`)
  expect(button(`Commits (${CAPPED_COUNT})`)).toBeDefined()
})

test("a since merge base compare of unrelated histories offers to compare directly", async () => {
  const { store } = await mount({ comparison: { ...BRANCHES, merge_base: null, no_merge_base: true, files: [], total: 0, truncated: false } })

  expect(document.body.textContent).toContain(NO_MERGE_BASE)
  expect(document.body.textContent).not.toContain(NO_FILES)
  await click(button(SWITCH_TO_DIRECT))
  expect(shownCompare(store)).toEqual({ kind: "compare", ...WORKTREE, base: MAIN, head: FEATURE, direct: true })
})

test("a typed revision no ref names is offered as it stands", async () => {
  const { store } = await mount()
  await click(button("Base: main"))
  const field = document.querySelector<HTMLInputElement>('input[aria-label="Revision"]')!
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(field, BASE_ID)
    field.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await click(option(BASE_ID))

  expect(shownCompare(store)).toMatchObject({ base: { rev: BASE_ID }, head: FEATURE })
})

test("Swap Sides trades the base and the head and keeps how they compare", async () => {
  const { store } = await mount({ direct: true })
  await click(button(SWAP))

  expect(shownCompare(store)).toEqual({ kind: "compare", ...WORKTREE, base: FEATURE, head: MAIN, direct: true })
})

test.each<[string, boolean, string, boolean]>([
  ["Direct compares the sides as they are", false, DIRECT, true],
  ["Since merge base compares from where they met", true, SINCE_MERGE_BASE, false],
])("%s", async (_, direct, choice, chosen) => {
  const { store, client } = await mount({ direct })
  expect(button(choice).getAttribute("aria-pressed")).toBe("false")
  expect(client.compare.mock.calls.map(([query]) => query)).toEqual([{ base: "main", head: "feature", direct }])

  await click(button(choice))
  expect(shownCompare(store)).toEqual({ kind: "compare", ...WORKTREE, base: MAIN, head: FEATURE, ...chosen ? { direct: true } : {} })
})

test.each<[string, Mount, boolean, string | undefined]>([
  ["two revisions check how they merge", {}, true, undefined],
  ["a working tree head asks to commit first", { head: {} }, false, COMMIT_TO_CHECK],
  ["folders say nothing of merging", { base: { ...MAIN, path: "left" }, head: { ...FEATURE, path: "right" } }, false, undefined],
])("%s", async (_, options, checks, text) => {
  const { client } = await mount(options)

  expect(client.mergeability.mock.calls.length).toBe(checks ? 1 : 0)
  if (checks) expect(client.mergeability.mock.calls[0]).toEqual([BASE_ID, HEAD_ID])
  if (text) expect(bannerText()).toBe(text)
  if (!checks && !text) expect(banner()).toBeNull()
})

test("conflicts list each file, and Preview Conflict opens its read-only merge in a tab", async () => {
  const { store } = await mount({ merges: [MERGES.conflicts] })
  const conflicts = MERGES.conflicts as Extract<Mergeability, { state: "conflicts" }>

  expect(banner()!.querySelectorAll('[aria-label="Conflicting files"] li:not([role="note"])').length).toBe(conflicts.files.length)
  await click(button(`${PREVIEW_CONFLICT} in ${CONFLICT_PATH}`))

  const preview = { kind: "merge-preview" as const, ...WORKTREE, path: CONFLICT_PATH, base: BASE_ID, head: HEAD_ID, baseLabel: "main", headLabel: "feature" }
  expect(store.getState().center.tabs[tabId(preview)]).toEqual(preview)
})

test.each<[string, Mergeability[], string]>([
  ["settles", [MERGES.checking, MERGES.clean], "Able to merge. feature merges into main without conflicts."],
  ["is still at work, it says to refresh", [MERGES.checking], STILL_CHECKING],
])("a check the server is still working out asks once more, and when it %s", async (_, merges, settled) => {
  jest.useFakeTimers()
  const { client } = await mount({ merges })
  expect(bannerText()).toBe(CHECKING)

  await act(async () => { jest.advanceTimersByTime(RECHECK_MS) })
  expect(bannerText()).toBe(settled)
  await act(async () => { jest.advanceTimersByTime(RECHECK_MS) })
  expect(client.mergeability).toHaveBeenCalledTimes(2)
})

test("Refresh reads the comparison and its mergeability again", async () => {
  const { client } = await mount()
  await click(button(REFRESH))

  expect(client.compare).toHaveBeenCalledTimes(2)
  expect(client.mergeability).toHaveBeenCalledTimes(2)
})

test("each file's diff is read once it nears the view, across the range the comparison resolved", async () => {
  spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
    return new DOMRect(0, this.matches("section") ? FAR_BELOW : 0, WIDTH, 0)
  })
  const { client } = await mount()
  expect(section(RENAME_TITLE)).not.toBeNull()
  expect(client.diff).not.toHaveBeenCalled()

  await nearAll()

  expect(client.diff.mock.calls.map(([query]) => query)).toContainEqual({ path: "right/shared.txt", from: "left/shared.txt", target: "range", base: BASE_ID, revision: HEAD_ID })
})

test("a working tree compare reads each diff against the working tree, and its changes open with the folders to step through", async () => {
  const { store, client } = await mount({ base: {}, head: { rev: "HEAD" }, comparison: WORKING })
  expect(document.querySelector('[role="tablist"]')).toBeNull()
  await nearAll()
  expect(client.diff.mock.calls.map(([query]) => query)).toContainEqual({ path: "loose.txt", target: "compare", revision: HEAD_ID })

  await click(button("Open Changes", section("loose.txt")))
  const diff = Object.values(store.getState().center.tabs).find(tab => tab.kind === "diff")
  expect(diff).toMatchObject({ path: "loose.txt", target: "compare", revision: HEAD_ID, folders: { base: "", head: "" } })
})

test("Commits lists what the head has, and each opens in a commit tab", async () => {
  const { store } = await mount()
  await click(button(`Commits (${BRANCHES.ahead})`))
  const commit = BRANCHES.commits[0]!

  expect(document.querySelector('[aria-label="Commits"]')!.textContent).toContain(commit.summary)
  await click(button(OPEN_COMMIT))
  const opened = { kind: "commit" as const, ...WORKTREE, id: commit.id }
  expect(store.getState().center.tabs[tabId(opened)]).toEqual(opened)
})

/** Feature checked out instead of main, with the head a branch. */
const ON_FEATURE: Mount = { current: "feature", comparison: { ...BRANCHES, head: { ...BRANCHES.head!, kind: "branch" } } }

test.each<[string, Mount, string | null]>([
  ["merges a clean head into the checked-out base", {}, MERGE],
  ["merges a fast-forward", { merges: [MERGES.fast_forward] }, MERGE],
  ["merges into conflicts", { merges: [MERGES.conflicts] }, MERGE],
  ["offers nothing already up to date", { merges: [MERGES.up_to_date] }, null],
  ["offers nothing with no common history", { merges: [MERGES.unrelated] }, null],
  ["updates the checked-out head from a base ahead of it", { ...ON_FEATURE, merges: [MERGES.up_to_date] }, "Update feature from main"],
  ["offers nothing when the checked-out head has the base", { ...ON_FEATURE, merges: [MERGES.fast_forward] }, null],
  ["asks to check out the base when neither side is", { current: "other" }, SWITCH],
])("the banner %s", async (_, options, control) => {
  await mount(options)

  const labels = [...banner()!.querySelectorAll("button")].map(element => element.textContent).filter(text => text === MERGE || text === SWITCH || text?.startsWith("Update"))
  expect(labels).toEqual(control ? [control] : [])
  if (control === SWITCH) expect(banner()!.textContent).toContain("Check out main to merge")
})

test.each<[string, Mount, string | null, Partial<MergeRequest> & Pick<MergeRequest, "strategy">]>([
  ["Merge commits a clean merge", {}, null, { strategy: "no_fast_forward" }],
  ["Merge only fast-forwards where it can", { merges: [MERGES.fast_forward] }, null, { strategy: "fast_forward_only" }],
  ["Fast-forward Only asks git to only fast-forward", { merges: [MERGES.fast_forward] }, STRATEGIES.fast_forward_only, { strategy: "fast_forward_only" }],
  ["Squash stages the changes", {}, STRATEGIES.squash, { strategy: "squash" }],
  ["Create Merge Commit commits even a fast-forward", { merges: [MERGES.fast_forward] }, STRATEGIES.no_fast_forward, { strategy: "no_fast_forward" }],
  ["Update merges the base into the checked-out head", { ...ON_FEATURE, merges: [MERGES.up_to_date] }, null, { revision: BASE_ID, name: "main", expected_branch: "feature", expected_head: HEAD_ID, strategy: "fast_forward_only" }],
])("%s after it is confirmed", async (_, options, strategy, sent) => {
  const { client } = await mount(options)
  const primary = [...banner()!.querySelectorAll("button")].find(element => element.textContent === MERGE || element.textContent?.startsWith("Update"))!
  if (strategy) {
    await menu(MERGE_OPTIONS)
    await choose(menuItem(strategy))
  } else await click(primary)
  expect(client.merge).not.toHaveBeenCalled()

  await confirm()

  expect(client.merge.mock.calls.map(([request]) => request)).toEqual([{ revision: HEAD_ID, name: "feature", expected_branch: "main", expected_head: BASE_ID, ...sent }])
})

test("Fast-forward Only is off for a merge that cannot fast-forward", async () => {
  await mount()
  await menu(MERGE_OPTIONS)

  expect(menuItem(STRATEGIES.fast_forward_only).hasAttribute("data-disabled")).toBe(true)
  expect(menuItem(STRATEGIES.squash).hasAttribute("data-disabled")).toBe(false)
})

test("a merge that stops on conflicts shows Changes with the first conflict in the merge editor", async () => {
  const { store, client, router } = await mount({ merges: [MERGES.conflicts], merge: async () => { throw new WorkbenchError(409, STOPPED, { error: STOPPED, reason: MERGE_CONFLICTS }) } })
  await click(button(MERGE))
  await confirm()

  expect(client.status).toHaveBeenCalledTimes(1)
  expect(router.state.location.search).toMatchObject({ panel: "changes" })
  const merge = { kind: "merge" as const, ...WORKTREE, path: CONFLICT_PATH }
  expect(store.getState().center.tabs[tabId(merge)]).toEqual(merge)
})

test("a merge refused because HEAD moved says so and opens nothing", async () => {
  const { store, client } = await mount({ merge: async () => { throw new WorkbenchError(409, STALE, { error: STALE }) } })
  await click(button(MERGE))
  await confirm()

  expect(document.querySelector('[role="alert"]')!.textContent).toBe(STALE)
  expect(client.status).not.toHaveBeenCalled()
  expect(Object.values(store.getState().center.tabs).some(tab => tab.kind === "merge")).toBe(false)
})

test("a revision compared with the working tree can read it directly", async () => {
  const { store, client } = await mount({ head: {}, comparison: WORKING })
  await click(button(DIRECT))

  expect(client.compare.mock.calls.map(([query]) => query)).toEqual([{ base: "main", direct: false }])
  expect(shownCompare(store)).toEqual({ kind: "compare", ...WORKTREE, base: MAIN, head: {}, direct: true })
})

const ON_REMOTE_FEATURE: Mount = { ...ON_FEATURE, remote: true, connected: true }

test.each<[string, Mount, boolean]>([
  ["offered for the checked-out head into a base branch", ON_REMOTE_FEATURE, true],
  ["not offered for a head that is not checked out", { remote: true, connected: true }, false],
  ["not offered for a remote no service connects", { ...ON_FEATURE, remote: true }, false],
  ["not offered for a worktree with no remote", { ...ON_FEATURE, connected: true }, false],
  ["not offered into a tag", { ...ON_REMOTE_FEATURE, comparison: { ...ON_FEATURE.comparison!, base: { ...BRANCHES.base!, kind: "tag" } } }, false],
])("Create pull request is %s", async (_, options, shown) => {
  await mount(options)

  expect(!!button(CREATE_REQUEST)).toBe(shown)
})

test("Create pull request opens the form with the compare's base as the base branch", async () => {
  await mount(ON_REMOTE_FEATURE)
  await click(button(CREATE_REQUEST))

  const dialog = document.querySelector<HTMLElement>('[role="dialog"]')!
  expect(dialog.textContent).toContain("Propose the commits on feature for review.")
  const field = [...dialog.querySelectorAll("label")].find(label => label.firstChild?.textContent === "Base branch")!.querySelector("input")!
  expect(field.value).toBe("main")
})

test("Switch checks out the base to merge into", async () => {
  const { client } = await mount({ current: "other" })
  await click(button(SWITCH))

  expect(client.switchBranch).toHaveBeenCalledWith("main")
})

test("a working tree compare reads itself and each diff shown again once the tree settles", async () => {
  jest.useFakeTimers()
  const { client, move } = await mount({ base: {}, head: { rev: "HEAD" }, comparison: WORKING })
  await nearAll()
  const reads = client.diff.mock.calls.length
  expect(reads).toBeGreaterThan(0)

  await move()
  await move()
  expect(client.compare).toHaveBeenCalledTimes(1)
  await act(async () => { jest.advanceTimersByTime(WORKING_REREAD_MS) })

  expect(client.compare).toHaveBeenCalledTimes(2)
  expect(client.diff.mock.calls.length).toBe(2 * reads)
  jest.useRealTimers()
})

test("a check asked again before the last one answered schedules no retry for it", async () => {
  jest.useFakeTimers()
  let answer: (value: Mergeability) => void = () => undefined
  const { client } = await mount({ merges: [new Promise<Mergeability>(resolve => { answer = resolve }), MERGES.clean] })
  await click(button(REFRESH))
  await act(async () => answer(MERGES.checking))

  await act(async () => { jest.advanceTimersByTime(RECHECK_MS) })
  expect(client.mergeability).toHaveBeenCalledTimes(2)
  jest.useRealTimers()
})

test("a remote base, which switching would leave behind, offers no Switch", async () => {
  const remoteBase = { ...BRANCHES, base: { ...BRANCHES.base!, name: "origin/main", kind: "remote" as const } }
  await mount({ current: "other", comparison: remoteBase, refs: { remote_names: ["origin"] } })

  expect(button(SWITCH)).toBeUndefined()
})

const REMOTE_BASE = { ...ON_FEATURE.comparison!, base: { ...BRANCHES.base!, name: "origin/main", kind: "remote" as const } }

test.each<[string, Mount["remotes"], boolean]>([
  ["the worktree's repository", [ORIGIN], true],
  ["another repository", [{ ...FORK, name: "origin" }], false],
  ["a remote the worktree does not list", [FORK], false],
])("Create pull request into a remote base on %s is offered: %p", async (_, remotes, shown) => {
  await mount({ ...ON_REMOTE_FEATURE, comparison: REMOTE_BASE, refs: { remote_names: ["origin", "fork"] }, remotes })

  expect(!!button(CREATE_REQUEST)).toBe(shown)
})

test("Create pull request for an unpublished head says it pushes the branch first", async () => {
  await mount(ON_REMOTE_FEATURE)
  await click(button(CREATE_REQUEST))

  expect(document.querySelector('[role="dialog"]')!.textContent).toContain(unpublishedBranch(requestNames(DESCRIPTOR.capabilities).noun))
})

test.each<[string, Mount, boolean]>([
  ["warns that an abort may not restore uncommitted changes", { merges: [MERGES.conflicts], status: EDITED }, true],
  ["says nothing of an abort for a clean worktree", { merges: [MERGES.conflicts] }, false],
  ["says nothing of an abort for a merge that cannot stop", { status: EDITED }, false],
])("the merge confirmation %s", async (_, options, warned) => {
  await mount(options)
  await click(button(MERGE))

  expect(document.querySelector('[role="dialog"]')!.textContent!.includes(UNCOMMITTED)).toBe(warned)
})
