import { afterEach, expect, jest, mock, spyOn, test } from "bun:test"
import { EditorView } from "@codemirror/view"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { HOME_TAB, tabId, worktreeKey, type CenterTab, type WorktreeTab } from "@/center/model"
import { fallbackStructure } from "#web/diff/model"
import { EVENTS_PATH } from "@/events/stream"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { SHEET_HASH_HEADER } from "@/media/sheet"
import { SAVED } from "#web/media/sheet-words"
import type { Worktree } from "@/projects/api"
import { appRouter } from "#web/router"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import DiffTab from "./diff-tab"
import { publishWorkbench, retractWorkbench, type HostedWorkbench } from "./editors"
import { WORKING_REREAD_MS } from "./source-control/compare-tab/use-compare"
import FileTab from "./file-tab"
import { BINARY_FILE, VIEW_AS_TEXT } from "./binary-file"
import { ADD_AS_PROJECT, CONFIG_AS_TYPED, LOOSE_TEXT, LOOSE_UNSERVED } from "./hosted-tab"
import { WorkbenchError } from "@/workbench/client"
import type { Document } from "@/workbench/model"
import { NO_NOTES } from "#web/annotate/notes-list"
import type { GitStatus } from "@/workbench/schema"
import type { TextView } from "@/store/center"

const WORKTREE = { node: SELF_NODE, worktree: "w1" }
const KEY = worktreeKey(WORKTREE)
const PATH = "README.md"
const FILE: Extract<WorktreeTab, { kind: "file" }> = { kind: "file", ...WORKTREE, path: PATH }
const FILE_ID = tabId(FILE)
const STAGED: Extract<WorktreeTab, { kind: "diff" }> = { kind: "diff", ...WORKTREE, path: "a.ts", target: "staged" }
const WORKING: CenterTab = { ...STAGED, path: "b.ts", target: "working" }
const STATUS = { conflicts: [], staged: [{ path: "a.ts", status: "M" }], unstaged: [{ path: "b.ts", status: "M" }], untracked: [] } as unknown as GitStatus
const PREVIOUS = '[aria-label="Previous changed file"]'
const NEXT = '[aria-label="Next changed file"]'
const LOOSE_BANNER = '[data-testid="loose-banner"]'
const CONFIG_BANNER = '[data-testid="config-banner"]'
const OCTET_STREAM = "application/octet-stream"
const PNG_TYPE = "image/png"
const LOOSE: Worktree = { id: WORKTREE.worktree, root: "/elsewhere", branch: null, main: false, sessions: [], node: SELF_NODE }

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []
const spies: { mockRestore: () => void }[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  for (const spy of spies.splice(0)) spy.mockRestore()
  retractWorkbench(KEY)
  document.body.replaceChildren()
})

function onlineStore(): AppStore {
  const store = createAppStore({
    fetch: async (path) => (path === EVENTS_PATH ? new Promise<Response>(() => undefined) : Response.json([])),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.setState({ connection: "online" })
  return store
}

function host(draft: string, unserved = false) {
  const document: Document = { path: PATH, snapshot: { kind: "text", contents: "# Saved", hash: "h1" }, draft, revision: 0, saving: false, issue: null, error: null }
  const workbench = { documents: { [PATH]: document }, status: STATUS, batch: { sequence: 0, moved: 0, paths: new Set(), git: false, all: false }, unserved, save: async () => undefined, update: () => undefined, read: async () => undefined }
  const client = { worktreeId: WORKTREE.worktree, diff: () => new Promise(() => undefined) }
  publishWorkbench(KEY, { worktree: {}, client, workbench } as unknown as HostedWorkbench)
}

async function mount(store: AppStore, tab: ReactNode) {
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
  await router.load()
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () =>
    root.render(
      <RouterContextProvider router={router}>
        <StoreContext.Provider value={store}>{tab}</StoreContext.Provider>
      </RouterContextProvider>
    )
  )
}

const mountFile = (store: AppStore) => mount(store, <FileTab id={FILE_ID} tab={FILE} shown={false} focused={false} />)

test("an edited preview is kept", async () => {
  const store = onlineStore()
  store.getState().openFile(WORKTREE, PATH)
  host("# Edited")

  await mountFile(store)

  expect(store.getState().center.groups.main!.preview).toBeUndefined()
})

test("an unedited preview stays a preview", async () => {
  const store = onlineStore()
  store.getState().openFile(WORKTREE, PATH)
  host("# Saved")

  await mountFile(store)

  expect(store.getState().center.groups.main!.preview).toBe(FILE_ID)
})

test.each<[string, string, "tracked" | "untracked" | "conflicts" | "truncated" | "ignored", boolean]>([
  ["tracked", "# Saved", "tracked", true],
  ["empty tracked", "", "tracked", true],
  ["ignored", "", "ignored", false],
  ["untracked", "", "untracked", false],
  ["conflicted", "# Saved", "conflicts", false],
  ["incomplete status", "# Saved", "truncated", false],
])("the change gutter handles a %s file", async (_, old, kind, marked) => {
  const store = onlineStore()
  store.getState().openFile(WORKTREE, PATH)
  store.getState().setTextView(FILE_ID, "source")
  const status: GitStatus = { branch: "main", conflicts: [], staged: [], unstaged: [], untracked: [], truncated: kind === "truncated", operation: null }
  if (kind === "untracked" || kind === "conflicts") status[kind].push({ path: PATH, status: "M" })
  const file: Document = { path: PATH, snapshot: { kind: "text", contents: old, hash: "h1" }, draft: "# Draft", revision: 0, saving: false, issue: null, error: null }
  const diff = mock(async () => ({ etag: "v1", value: { path: PATH, old, new: old, binary: false, structure: fallbackStructure(old, old) } }))
  const tree = mock(async () => ({ entries: [{ path: PATH, kind: "file", symlink: false, bytes: 0, ignored: kind === "ignored" }], truncated: false }))
  const client = { worktreeId: WORKTREE.worktree, diff, tree, previewDiff: () => new Promise(() => undefined) }
  const workbench = { documents: { [PATH]: file }, status, batch: { sequence: 0, paths: new Set(), git: false, all: false }, update: () => undefined }
  publishWorkbench(KEY, { worktree: {}, client, workbench } as unknown as HostedWorkbench)
  await mountFile(store)
  await settled(() => document.querySelector(marked ? ".cm-change-marker" : ".cm-editor"))
  expect(document.querySelector(".cm-change-marker") !== null).toBe(marked)
  expect(diff.mock.calls.length).toBe(kind === "untracked" || kind === "conflicts" || kind === "truncated" ? 0 : 1)
})

test("a file outside every project says so, and adds its folder as a project", async () => {
  const store = onlineStore()
  const addProject = mock(async (_path: string, _node?: NodeId) => true)
  store.setState({ addProject, looseWorktrees: { [KEY]: LOOSE } })
  store.getState().openFile(WORKTREE, PATH)
  host("# Saved")
  await mountFile(store)

  expect(document.querySelector(LOOSE_BANNER)?.textContent).toContain(LOOSE_TEXT)
  await act(async () => [...document.querySelectorAll("button")].find((button) => button.textContent === ADD_AS_PROJECT)!.click())

  expect(addProject).toHaveBeenCalledWith(LOOSE.root, SELF_NODE)
})

test("a file outside every project the server forgot says to open it again from a terminal", async () => {
  const store = onlineStore()
  store.setState({ looseWorktrees: { [KEY]: LOOSE } })
  store.getState().openFile(WORKTREE, PATH)
  host("# Saved", true)
  await mountFile(store)

  expect(document.querySelector(LOOSE_BANNER)?.textContent).toBe(LOOSE_UNSERVED)
})

test("a file in Caudra's config says saving writes it as typed", async () => {
  const store = onlineStore()
  store.getState().setCaudraMounts({ node: SELF_NODE, worktree: "main" }, [{ kind: "config", id: WORKTREE.worktree, root: "/home/me/.config/caudra" }])
  store.getState().openFile(WORKTREE, PATH)
  host("# Saved")
  await mountFile(store)

  expect(document.querySelector(CONFIG_BANNER)?.textContent).toBe(CONFIG_AS_TYPED)
})

test("a file in a project has no config banner", async () => {
  const store = onlineStore()
  store.getState().openFile(WORKTREE, PATH)
  host("# Saved")
  await mountFile(store)

  expect(document.querySelector(CONFIG_BANNER)).toBeNull()
})

test("a renamed file's diff reads its old side at the path it left, and unstaging moves both paths", async () => {
  const store = onlineStore()
  const tab: Extract<WorktreeTab, { kind: "diff" }> = { ...STAGED, path: "b.ts", from: "a.ts" }
  const diff = mock((_query: object) => new Promise(() => undefined))
  const unstage = mock(async (_paths: string[]) => undefined)
  const workbench = { documents: {}, status: { ...STATUS, staged: [{ path: "b.ts", from: "a.ts", status: "R" }] }, batch: { sequence: 0, moved: 0, paths: new Set(), git: false, all: false }, settle: async () => undefined }
  publishWorkbench(KEY, { worktree: {}, client: { worktreeId: WORKTREE.worktree, diff, unstage }, workbench } as unknown as HostedWorkbench)
  await mount(store, <DiffTab id={tabId(tab)} tab={tab} />)

  expect(diff.mock.calls[0][0]).toEqual({ path: "b.ts", from: "a.ts", target: "staged" })
  expect(document.body.textContent).toContain("a.ts → b.ts")
  await act(async () => [...document.querySelectorAll("button")].find(button => button.textContent === "Unstage")!.click())
  expect(unstage).toHaveBeenCalledWith(["b.ts", "a.ts"])
})

test("the next changed file takes the diff's place and stays a preview", async () => {
  const store = onlineStore()
  store.getState().openDiff(WORKTREE, STAGED.path, STAGED.target)
  host("# Saved")
  await mount(store, <DiffTab id={tabId(STAGED)} tab={STAGED} />)
  expect(document.querySelector<HTMLButtonElement>(PREVIOUS)!.disabled).toBe(true)

  await act(async () => document.querySelector<HTMLButtonElement>(NEXT)!.click())

  const main = store.getState().center.groups.main!
  expect(main.tabs).toEqual([HOME_TAB, tabId(WORKING)])
  expect(main.active).toBe(tabId(WORKING))
  expect(main.preview).toBe(tabId(WORKING))
})

const COMPARE_BASE = "a".repeat(40)
const COMPARE_HEAD = "b".repeat(40)
const COMPARE_LABEL = "feature vs main"
const COMPARED: Extract<WorktreeTab, { kind: "diff" }> = { kind: "diff", ...WORKTREE, path: "right/a.ts", from: "left/a.ts", target: "compare", base: COMPARE_BASE, revision: COMPARE_HEAD, label: COMPARE_LABEL }
const FOLDERS = { base: "left", head: "right" }
const FROM_WORKING_TREE: Extract<WorktreeTab, { kind: "diff" }> = { kind: "diff", ...WORKTREE, path: "right/a.ts", from: "left/a.ts", target: "compare", revision: COMPARE_HEAD, label: COMPARE_LABEL, folders: FOLDERS }

/** Shows `tab` over a client whose comparison lists two files. `move` says the working tree changed at `paths`. */
async function mountCompared(tab: Extract<WorktreeTab, { kind: "diff" }>) {
  const store = onlineStore()
  store.getState().openCenterTab(tab, { focus: true, preview: true })
  const diff = mock((_query: object) => new Promise(() => undefined))
  const compare = mock(async (_query: object) => ({ files: [{ path: "right/a.ts", from: "left/a.ts" }, { path: "right/b.ts", from: "left/b.ts" }] }))
  const client = { worktreeId: WORKTREE.worktree, diff, compare }
  const workbench = { documents: {}, status: null, batch: { sequence: 0, moved: 0, paths: new Set<string>(), git: false, all: false }, settle: async () => undefined }
  publishWorkbench(KEY, { worktree: {}, client, workbench } as unknown as HostedWorkbench)
  await mount(store, <DiffTab id={tabId(tab)} tab={tab} />)
  const move = (paths: string[]) => act(async () => {
    workbench.batch = { ...workbench.batch, sequence: workbench.batch.sequence + 1, paths: new Set(paths) }
    publishWorkbench(KEY, { worktree: {}, client, workbench: { ...workbench } } as unknown as HostedWorkbench)
  })
  return { store, diff, compare, move }
}

test("a diff opened from a folder compare reads the compare, and steps through its folders' files", async () => {
  const { store, diff, compare } = await mountCompared({ ...COMPARED, folders: FOLDERS })

  expect(diff.mock.calls[0]![0]).toEqual({ path: "right/a.ts", from: "left/a.ts", target: "compare", base: COMPARE_BASE, revision: COMPARE_HEAD })
  expect(compare.mock.calls[0]![0]).toEqual({ base: COMPARE_BASE, head: COMPARE_HEAD, base_path: "left", head_path: "right", direct: true, files_only: true })
  expect(document.body.textContent).toContain(COMPARE_LABEL)
  await act(async () => document.querySelector<HTMLButtonElement>(NEXT)!.click())

  const next = { ...COMPARED, path: "right/b.ts", from: "left/b.ts", folders: FOLDERS }
  expect(store.getState().center.tabs[tabId(next)]).toEqual(next)
})

test("a compare diff from the working tree lists its files again once the tree settles, and reads its diff again when the old side's file changes", async () => {
  jest.useFakeTimers()
  const { diff, compare, move } = await mountCompared(FROM_WORKING_TREE)
  expect(compare.mock.calls.map(([query]) => query)).toEqual([{ head: COMPARE_HEAD, base_path: "left", head_path: "right", direct: true, files_only: true }])

  await move(["elsewhere.ts"])
  expect(compare).toHaveBeenCalledTimes(1)
  expect(diff).toHaveBeenCalledTimes(1)
  await act(async () => { jest.advanceTimersByTime(WORKING_REREAD_MS) })
  expect(compare).toHaveBeenCalledTimes(2)

  await move(["left/a.ts"])
  expect(diff).toHaveBeenCalledTimes(2)
  jest.useRealTimers()
})

test("a compare diff without a file list reads its file alone, with nowhere to step", async () => {
  const { compare } = await mountCompared(COMPARED)

  expect(compare).not.toHaveBeenCalled()
  expect(document.querySelector<HTMLButtonElement>(PREVIOUS)!.disabled).toBe(true)
  expect(document.querySelector<HTMLButtonElement>(NEXT)!.disabled).toBe(true)
})

/** "café" in Windows-1252, which is not UTF-8. */
const LATIN1 = new Uint8Array([0x63, 0x61, 0x66, 0xe9])
const BINARY_PATH = "latin.bin"
const IMAGE_PATH = "picture.png"
const BOOK_PATH = "budget.xlsx"
const XLSX_TYPE = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
const SETTLE_TIMEOUT_MS = 5000
const NOT_FOUND = 404
const MARKDOWN_PREVIEW = 'article[aria-label="Markdown preview"]'

/** Lets reads answer and lazy modules load until `check` holds. */
async function settled(check: () => unknown) {
  const deadline = Date.now() + SETTLE_TIMEOUT_MS
  while (!check()) {
    if (Date.now() > deadline) throw new Error("timed out")
    await act(async () => { await Bun.sleep(1) })
  }
}

test.each<[TextView, boolean, boolean]>([
  ["preview", false, true],
  ["split", true, true],
  ["source", true, false],
])("a Markdown file shown as %p has an editor %p and a preview %p", async (view, editor, preview) => {
  const store = onlineStore()
  store.getState().openFile(WORKTREE, PATH)
  store.getState().setTextView(FILE_ID, view)
  host("# Saved")

  await mount(store, <FileTab id={FILE_ID} tab={FILE} shown focused={false} />)
  await settled(() => (!editor || document.querySelector(".cm-editor")) && (!preview || document.querySelector(`${MARKDOWN_PREVIEW} h1`)))

  expect(document.querySelector(".cm-editor") !== null).toBe(editor)
  expect(document.querySelector(MARKDOWN_PREVIEW) !== null).toBe(preview)
})

/** Opens `path` as a binary file holding `bytes`, served in ranges and whole. */
async function mountBinary(path: string, contentType: string, bytes: Uint8Array, sourceOpen = false) {
  const store = onlineStore()
  const tab: Extract<WorktreeTab, { kind: "file" }> = { kind: "file", ...WORKTREE, path }
  store.getState().openFile(WORKTREE, path)
  store.getState().setSourceOpen(tabId(tab), sourceOpen)
  const file: Document = { path, snapshot: { kind: "binary", bytes: bytes.length, contentType, hash: "h1" }, draft: "", revision: 0, saving: false, issue: null, error: null }
  const send = mock(async (_url: string, init?: RequestInit) => {
    const [start, end] = new Headers(init?.headers).get("Range")!.slice("bytes=".length).split("-").map(Number)
    return new Response(bytes.slice(start, end + 1), { status: 206 })
  })
  const read = mock(async () => ({ status: 200, hash: "h1", etag: "", binary: true, contentType, contentRange: null, bytes: bytes.slice().buffer }))
  const client = { worktreeId: WORKTREE.worktree, readUrl: (filePath: string) => `/read?path=${filePath}`, send, read }
  const workbench = { documents: { [path]: file }, status: STATUS, batch: { sequence: 0, paths: new Set(), git: false, all: false }, update: () => undefined }
  publishWorkbench(KEY, { worktree: {}, client, workbench } as unknown as HostedWorkbench)
  await mount(store, <FileTab id={tabId(tab)} tab={tab} shown={false} focused={false} />)
  return { send, read }
}

const grid = (path: string) => document.querySelector(`[role="grid"][aria-label="${path}"]`)
const tabButton = (label: string) => [...document.querySelectorAll("button")].find(button => button.textContent === label)!

test("a binary file shows its bytes in the hex viewer, and as text in the encoding they look like", async () => {
  const { send, read } = await mountBinary(BINARY_PATH, OCTET_STREAM, LATIN1)
  await settled(() => grid(BINARY_PATH) && send.mock.calls.length)
  expect(document.body.textContent).toContain(BINARY_FILE)
  expect(send.mock.calls[0]![0]).toBe(`/read?path=${BINARY_PATH}`)
  expect(new Headers(send.mock.calls[0]![1]!.headers).get("Range")).toBe(`bytes=0-${LATIN1.length - 1}`)

  await act(async () => tabButton(VIEW_AS_TEXT).click())
  await settled(() => document.querySelector(".cm-content")?.textContent === "café")

  expect(read).toHaveBeenCalledTimes(1)
  expect(document.querySelector("select")!.value).toBe("windows-1252")
  expect(grid(BINARY_PATH)).toBeNull()
  expect(EditorView.findFromDOM(document.querySelector<HTMLElement>(".cm-editor")!)!.state.readOnly).toBe(true)
})

test.each([[false, false], [true, true]])("a binary file with a preview shows its bytes with source open %p: %p", async (sourceOpen, shown) => {
  await mountBinary(IMAGE_PATH, PNG_TYPE, LATIN1, sourceOpen)
  await settled(() => !sourceOpen || grid(IMAGE_PATH))

  expect(grid(IMAGE_PATH) !== null).toBe(shown)
})

test.each([true, false])("a workbook opens as it is on disk to edit, with notes beside it, and draws its grid only while its tab shows: %p", async (shown) => {
  const requests: string[] = []
  spies.push(spyOn(globalThis, "fetch").mockImplementation((async (input: string) => {
    requests.push(input)
    return new Response(new Uint8Array(LATIN1), { headers: { [SHEET_HASH_HEADER]: "h1" } })
  }) as unknown as typeof fetch))
  const store = onlineStore()
  const tab: Extract<WorktreeTab, { kind: "file" }> = { kind: "file", ...WORKTREE, path: BOOK_PATH }
  store.getState().openFile(WORKTREE, BOOK_PATH)
  const file: Document = { path: BOOK_PATH, snapshot: { kind: "binary", bytes: LATIN1.length, contentType: XLSX_TYPE, hash: "h1" }, draft: "", revision: 0, saving: false, issue: null, error: null }
  const workbench = { documents: { [BOOK_PATH]: file }, status: STATUS, batch: { sequence: 0, paths: new Set(), git: false, all: false }, update: () => undefined }
  const client = {
    worktreeId: WORKTREE.worktree,
    read: async () => {
      throw new WorkbenchError(NOT_FOUND, "missing")
    },
  }
  publishWorkbench(KEY, { worktree: { root: "/repo" }, client, workbench } as unknown as HostedWorkbench)
  await mount(store, <FileTab id={tabId(tab)} tab={tab} shown={shown} focused={false} />)
  await settled(() => document.querySelector('[data-testid="sheet-viewer"] [role="status"]')?.textContent === SAVED)

  expect(requests).toEqual([`/api/n/self/worktrees/${WORKTREE.worktree}/sheet?path=${BOOK_PATH}`])
  expect(document.querySelector('[data-testid="engine"]') !== null).toBe(shown)
  expect(document.querySelector('[data-testid="sheet-notes"]')?.textContent).toContain(NO_NOTES)
})
