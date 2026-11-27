import { afterAll, afterEach, beforeAll, expect, mock, test } from "bun:test"
import { act } from "react"

import { tabId, worktreeKey } from "@/center/model"
import { SELF_NODE } from "@/lib/node"
import { HEAD } from "@/workbench/compare"
import type { CommitRequest, GitOperation, GitRefs, GitStatus } from "@/workbench/schema"
import { CHANGES_VIEW } from "./file-view"
import { SPLIT_LAYOUT } from "."
import { NESTED_REPOSITORY } from "./change-list"
import { abortLabel } from "./operation-bar"
import { mountSourceControl, unmountAll } from "./testing"
import { COMPARE_BRANCHES } from "./toolbar"

const STATUS: GitStatus = {
  branch: "main",
  conflicts: [],
  staged: [{ path: "a.ts", status: "M" }],
  unstaged: [{ path: "src/app/main.ts", status: "M" }],
  untracked: [{ path: "notes.txt", status: "U" }],
  truncated: false,
  operation: null,
}
const TAG = "v1.0"
const BRANCH = "hotfix"
const REFS: GitRefs = { branches: [{ name: "main", target: "c1" }], remotes: [], tags: [{ name: TAG, target: "c0" }], current: "main", upstream: null, remote_names: ["origin"], branch_states: { default: null, branches: [] }, fetched_at: null }
const COMMAND = { stdout: "", stderr: "", truncated: false }
const MESSAGE = "fix: the thing"
const WORKTREE = { node: SELF_NODE, worktree: "w1" }
const RENAME = { path: "src/b.ts", from: "src/a.ts", status: "R" as const }
const DISCARD_TITLE = "Discard changes from disk?"
const NESTED = "vendor/kev"
const STORED_SPLIT = `react-resizable-panels:${SPLIT_LAYOUT}`
const SAVED_CHANGES_SIZE = 30
const VIEWPORT_PX = 600
const clientHeight = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientHeight")!

beforeAll(() => { Object.defineProperty(HTMLElement.prototype, "clientHeight", { configurable: true, get: () => VIEWPORT_PX }) })
afterEach(() => { unmountAll(); localStorage.clear() })
afterAll(() => { Object.defineProperty(HTMLElement.prototype, "clientHeight", clientHeight) })

async function mount(status: GitStatus, refs = REFS) {
  const client = {
    refs: async () => refs,
    graph: () => new Promise(() => undefined),
    stashes: async () => ({ stashes: [] }),
    stage: mock(async (_paths: string[]) => undefined),
    unstage: mock(async (_paths: string[]) => undefined),
    commit: mock(async (_request: CommitRequest) => COMMAND),
    createBranch: mock(async (_name: string, _from?: string) => COMMAND),
    abort: mock(async (_expected: string) => COMMAND),
  }
  return { client, ...await mountSourceControl(client, status) }
}

const region = (name: string) => document.querySelector<HTMLElement>(`section[aria-label="${name}"]`)
const button = (name: string) => document.querySelector<HTMLButtonElement>(`button[aria-label="${name}"]`)
const commitButton = (label: string) => [...document.querySelectorAll<HTMLButtonElement>("button[type=submit]")].find(element => element.textContent === label)!
const option = (label: string) => [...document.querySelectorAll<HTMLButtonElement>('[role="option"]')].find(element => element.textContent?.startsWith(label))!

/** The focused row by its label, its title, or else its text. */
function focused(): string | null {
  const element = document.activeElement!
  return element.getAttribute("aria-label") ?? element.getAttribute("title") ?? element.textContent
}

async function press(key: string, init: KeyboardEventInit = {}) {
  await act(async () => {
    document.activeElement!.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, cancelable: true, key, ...init }))
    await new Promise(resolve => requestAnimationFrame(resolve))
  })
}

async function focusFirstRow() {
  await act(async () => document.querySelector<HTMLElement>('[data-row][tabindex="0"]')!.focus())
}

function type(text: string) {
  const field = document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Commit message"]')!
  Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(field, text)
  field.dispatchEvent(new Event("input", { bubbles: true }))
}

test("staged files, then changes with untracked files among them; an empty merge group stays hidden", async () => {
  await mount(STATUS)

  expect(region("Merge Changes")).toBeNull()
  expect(region("Staged Changes")!.textContent).toContain("a.ts")
  const changes = region("Changes")!
  expect(changes.querySelector('[aria-label="Git status M src/app/main.ts"]')).not.toBeNull()
  expect(changes.querySelector('[aria-label="Git status U notes.txt"]')).not.toBeNull()
  expect(changes.querySelector('[aria-label="Discard notes.txt"]')).not.toBeNull()
})

test("each group's region is a box as tall as its rows, below the one before it", async () => {
  await mount(STATUS)

  const px = (element: Element, property: "top" | "height") => parseFloat((element as HTMLElement).style[property])
  const [staged, changes] = [region("Staged Changes")!, region("Changes")!]
  for (const section of [staged, changes]) {
    const rows = [...section.children]
    expect(px(section, "height")).toBe(rows.reduce((sum, row) => sum + px(row, "height"), 0))
    expect(px(rows[0]!, "top")).toBe(0)
  }
  expect(px(changes, "top")).toBe(px(staged, "top") + px(staged, "height"))
})

test("changes show in folders unless the stored view is a list", async () => {
  const folder = () => region("Changes")!.querySelector('button[aria-expanded][title="src/app"]')
  await mount(STATUS)
  expect(folder()).not.toBeNull()
  unmountAll()

  localStorage.setItem(CHANGES_VIEW, "list")
  await mount(STATUS)
  expect(folder()).toBeNull()
  expect(region("Changes")!.querySelector('[aria-label="Git status M src/app/main.ts"]')!.textContent).toContain("src/app")
})

test.each([["Staged Changes", "a.ts"], ["Changes", "src/app/main.ts"]])("Open File in %s opens %s and selects it in Files", async (group, path) => {
  const { store, router } = await mount(STATUS)

  await act(async () => region(group)!.querySelector<HTMLButtonElement>(`button[aria-label="Open File ${path}"]`)!.click())

  const tab = { kind: "file" as const, ...WORKTREE, path }
  expect(store.getState().center.tabs[tabId(tab)]).toEqual(tab)
  expect(store.getState().revealPath[worktreeKey(WORKTREE)]?.path).toBe(path)
  expect(router.state.location.search).toMatchObject({ panel: "files" })
})

test("a nested repository's row selects its folder in Files, opens no tab, and stages or discards nothing", async () => {
  const { client, store, router } = await mount({ ...STATUS, untracked: [{ path: NESTED, status: "U", repository: true }] })
  const tabs = store.getState().center.tabs
  const row = button(`${NESTED_REPOSITORY} ${NESTED}`)!

  expect(button(`Stage ${NESTED}`)).toBeNull()
  expect(button(`Discard ${NESTED}`)).toBeNull()
  expect(button(`Open File ${NESTED}`)).toBeNull()
  await act(async () => row.click())
  await act(async () => row.focus())
  await press(" ")

  expect(store.getState().center.tabs).toEqual(tabs)
  expect(store.getState().revealPath[worktreeKey(WORKTREE)]?.path).toBe(NESTED)
  expect(router.state.location.search).toMatchObject({ panel: "files" })
  expect(client.stage).not.toHaveBeenCalled()
})

test("Open File is off for a deleted file", async () => {
  await mount({ ...STATUS, unstaged: [{ path: "gone.ts", status: "D" }] })

  expect(button("Open File gone.ts")!.disabled).toBe(true)
})

test("stage sends the file's path", async () => {
  const { client } = await mount(STATUS)

  await act(async () => button("Stage src/app/main.ts")!.click())

  expect(client.stage).toHaveBeenCalledWith(["src/app/main.ts"])
})

test("a rename is one row reading new ← old, which stages both paths and opens its diff from the old path", async () => {
  const { client, store } = await mount({ ...STATUS, unstaged: [RENAME] })
  const row = region("Changes")!.querySelector<HTMLButtonElement>(`[aria-label="Git status R ${RENAME.path}"]`)!
  expect(row.textContent).toContain(`← ${RENAME.from}`)

  await act(async () => button(`Stage ${RENAME.path}`)!.click())
  expect(client.stage).toHaveBeenCalledWith([RENAME.path, RENAME.from])
  await act(async () => row.click())

  const tab = { kind: "diff" as const, ...WORKTREE, path: RENAME.path, from: RENAME.from, target: "working" as const }
  expect(store.getState().center.tabs[tabId(tab)]).toEqual(tab)
})

test("a Merge Changes row opens the merge editor, and Enter does too", async () => {
  const conflicted = "both.txt"
  const { store } = await mount({ ...STATUS, conflicts: [{ path: conflicted, status: "U" }] })
  const merge = { kind: "merge" as const, ...WORKTREE, path: conflicted }

  await act(async () => region("Merge Changes")!.querySelector<HTMLButtonElement>(`[aria-label="Git status U ${conflicted}"]`)!.click())
  expect(store.getState().center.tabs[tabId(merge)]).toEqual(merge)
  store.getState().dropCenterTab(tabId(merge))

  await act(async () => region("Merge Changes")!.querySelector<HTMLButtonElement>(`[aria-label="Git status U ${conflicted}"]`)!.focus())
  await press("Enter")
  expect(store.getState().center.tabs[tabId(merge)]).toEqual(merge)
})

test("commit waits for a message and then commits it", async () => {
  const { client } = await mount(STATUS)
  expect(commitButton("Commit").disabled).toBe(true)

  await act(async () => type(MESSAGE))
  expect(commitButton("Commit").disabled).toBe(false)
  await act(async () => commitButton("Commit").click())

  expect(client.commit).toHaveBeenCalledWith({ message: MESSAGE, amend: false, all: false })
})

test("with nothing staged, Commit Tracked commits every tracked change", async () => {
  const { client } = await mount({ ...STATUS, staged: [] })

  await act(async () => type(MESSAGE))
  await act(async () => commitButton("Commit Tracked").click())

  expect(region("Staged Changes")).toBeNull()
  expect(client.commit).toHaveBeenCalledWith({ message: MESSAGE, amend: false, all: true })
})

test("only untracked files keep commit disabled whatever the message", async () => {
  await mount({ ...STATUS, staged: [], unstaged: [] })

  await act(async () => type(MESSAGE))

  expect(commitButton("Commit").disabled).toBe(true)
})

test("the commit menu offers tracked and amend commits, each off for its own reason", async () => {
  const { client } = await mount(STATUS)

  await act(async () => button("More commit actions")!.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0 })))
  const items = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')]
  expect(Object.fromEntries(items.map(item => [item.textContent, item.hasAttribute("data-disabled")]))).toMatchObject({
    "Commit": true, "Commit Tracked": true, "Commit (Amend)": false, "Commit Tracked (Amend)": false, "Commit & Push": true,
  })
  await act(async () => items.find(item => item.textContent === "Commit Tracked (Amend)")!.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, key: "Enter" })))

  expect(client.commit).toHaveBeenCalledWith({ message: "", amend: true, all: true })
})

const UPSTREAM = { name: "origin/main", tip: "c1", ahead: 0, behind: 0, merge_base: "c1" }
const ON_BRANCH: GitRefs = { ...REFS, branches: [...REFS.branches, { name: BRANCH, target: "c2" }], current: BRANCH }

test.each<[string, GitRefs, string, string]>([
  ["the branch's upstream", { ...REFS, upstream: UPSTREAM }, UPSTREAM.name, "main"],
  ["the default branch", { ...ON_BRANCH, branch_states: { default: { name: UPSTREAM.name, target: "c1" }, branches: [] } }, UPSTREAM.name, BRANCH],
  ["another branch", ON_BRANCH, "main", BRANCH],
  ["another branch with HEAD detached", { ...REFS, current: null }, "main", HEAD],
])("Compare Branches compares the checked-out branch with %s", async (_, refs, base, head) => {
  const { store } = await mount(STATUS, refs)
  await act(async () => button("More Actions…")!.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0 })))
  await act(async () => [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(item => item.textContent === COMPARE_BRANCHES)!.click())

  expect(Object.values(store.getState().center.tabs).find(tab => tab.kind === "compare")).toEqual({ kind: "compare", ...WORKTREE, base: { rev: base }, head: { rev: head } })
})

test("Create new branch from… picks a tag, then names the branch", async () => {
  const { client } = await mount(STATUS)
  await act(async () => button("Branch main, switch branch")!.click())
  await act(async () => option("Create new branch from…").click())
  expect(document.querySelector('[role="listbox"]')!.getAttribute("aria-label")).toBe("Start points")

  await act(async () => option(TAG).click())
  const name = document.querySelector<HTMLInputElement>('input[aria-label="Branch name"]')!
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(name, BRANCH)
    name.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await act(async () => name.form!.requestSubmit())

  expect(client.createBranch).toHaveBeenCalledWith(BRANCH, TAG)
})

test("one row takes Tab, and arrows, Home and End move it through headers, folders and files", async () => {
  await mount(STATUS)
  expect(document.querySelectorAll('[data-row][tabindex="0"]')).toHaveLength(1)
  await focusFirstRow()
  expect(focused()).toBe("Staged Changes")

  await press("ArrowDown")
  expect(focused()).toBe("Git status M a.ts")
  await press("End")
  expect(focused()).toBe("Git status U notes.txt")
  await press("ArrowUp")
  expect(focused()).toBe("Git status M src/app/main.ts")
  await press("Home")
  expect(focused()).toBe("Staged Changes")
  expect(document.querySelectorAll('[data-row][tabindex="0"]')).toHaveLength(1)
})

test("Left folds a folder or group and moves from a file to its parent; Right unfolds, then moves in", async () => {
  await mount(STATUS)
  await focusFirstRow()
  await press("End")
  await press("ArrowUp")

  await press("ArrowLeft")
  expect(focused()).toBe("src/app")
  await press("ArrowLeft")
  expect(button("Git status M src/app/main.ts")).toBeNull()
  await press("ArrowRight")
  expect(button("Git status M src/app/main.ts")).not.toBeNull()
  await press("ArrowRight")
  expect(focused()).toBe("Git status M src/app/main.ts")

  await press("ArrowLeft")
  await press("ArrowLeft")
  await press("ArrowLeft")
  expect(focused()).toBe("Changes")
  await press("ArrowLeft")
  expect(button("Git status U notes.txt")).toBeNull()
})

test("Enter opens a file's diff and Alt+Enter opens the file and reveals it", async () => {
  const { store } = await mount(STATUS)
  await focusFirstRow()
  await press("ArrowDown")

  await press("Enter")
  const diff = { kind: "diff" as const, ...WORKTREE, path: "a.ts", target: "staged" as const }
  expect(store.getState().center.tabs[tabId(diff)]).toEqual(diff)

  await press("Enter", { altKey: true })
  const file = { kind: "file" as const, ...WORKTREE, path: "a.ts" }
  expect(store.getState().center.tabs[tabId(file)]).toEqual(file)
  expect(store.getState().revealPath[worktreeKey(WORKTREE)]?.path).toBe("a.ts")
})

test("Space stages a file or a whole group and unstages a staged file", async () => {
  const { client } = await mount(STATUS)
  await focusFirstRow()

  await press("ArrowDown")
  await press(" ")
  expect(client.unstage).toHaveBeenCalledWith(["a.ts"])
  await press("ArrowDown")
  await press(" ")
  expect(client.stage).toHaveBeenCalledWith(["src/app/main.ts", "notes.txt"])
  await press("End")
  await press(" ")
  expect(client.stage).toHaveBeenLastCalledWith(["notes.txt"])
})

test("Delete asks before discarding a change, and leaves a staged one alone", async () => {
  await mount(STATUS)
  await focusFirstRow()

  await press("ArrowDown")
  await press("Delete")
  expect(document.querySelector('[role="dialog"]')).toBeNull()
  await press("End")
  await press("Delete")
  expect(document.querySelector('[role="dialog"]')!.textContent).toContain(DISCARD_TITLE)
})

test("the split between Changes and the Graph comes back as it was saved", async () => {
  localStorage.setItem(STORED_SPLIT, JSON.stringify({ changes: SAVED_CHANGES_SIZE, graph: 100 - SAVED_CHANGES_SIZE }))
  await mount(STATUS)

  expect(document.querySelector<HTMLElement>('[data-panel][id="changes"]')!.style.flexGrow).toBe(String(SAVED_CHANGES_SIZE))
})

test("no operation under way offers no abort", async () => {
  await mount(STATUS)

  expect(document.body.textContent).not.toContain("in progress")
})

test.each<[GitOperation, string, string]>([
  ["merge", "Abort Merge", "A merge is in progress."],
  ["cherry_pick", "Abort Cherry Pick", "A cherry-pick is in progress."],
  ["revert", "Abort Revert", "A revert is in progress."],
  ["rebase", "Abort Rebase", "A rebase is in progress."],
])("a %s under way offers %s, which asks first", async (operation, label, note) => {
  const { client } = await mount({ ...STATUS, operation })
  expect(abortLabel(operation)).toBe(label)
  expect(document.body.textContent).toContain(note)

  await act(async () => [...document.querySelectorAll("button")].find(element => element.textContent === label)!.click())
  expect(document.querySelector('[role="dialog"]')!.textContent).toContain(`${label}?`)
  expect(client.abort).not.toHaveBeenCalled()
  await act(async () => document.querySelector<HTMLFormElement>('[role="dialog"] form')!.requestSubmit())

  expect(client.abort.mock.calls).toEqual([[operation]])
})
