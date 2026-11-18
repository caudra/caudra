import { afterEach, expect, mock, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { EditorView } from "@codemirror/view"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { tabId, worktreeKey, type WorktreeTab } from "@/center/model"
import { EVENTS_PATH } from "@/events/stream"
import { SELF_NODE } from "@/lib/node"
import { appRouter } from "#web/router"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import { WorkbenchError } from "@/workbench/client"
import { publishWorkbench, retractWorkbench, type HostedWorkbench } from "#web/workbench/editors"
import type { Document } from "@/workbench/model"
import type { FileConflict, ResolveRequest } from "@/workbench/schema"
import { COMPLETE_MERGE, remainingLabel, RESET_RESULT } from "./editor"
import { ACCEPT_BOTH, ACCEPT_COMBINATION } from "./extensions"
import MergeTab, { CHOICE_LABELS, STALE_TEXT } from "./merge-tab"

const WORKTREE = { node: SELF_NODE, worktree: "w1" }
const KEY = worktreeKey(WORKTREE)
const PATH = "notes.txt"
const TAB: Extract<WorktreeTab, { kind: "merge" }> = { kind: "merge", ...WORKTREE, path: PATH }
const ID = tabId(TAB)
const MARKED = "a\n<<<<<<< HEAD\nB\n=======\nX\n>>>>>>> topic\nc\nD\n<<<<<<< HEAD\nE\n=======\nY\n>>>>>>> topic\n"
const STAGES = { base: "1", current: "2", incoming: "3" }

const region = (kind: FileConflict["regions"][number]["kind"], start: number, end: number) =>
  ({ kind, base: [start, end], ours: [start, end], theirs: [start, end], result: [start, end] }) as FileConflict["regions"][number]

/** Conflicts on lines 2 and 5, an incoming-only edit on line 4. */
const TWO: FileConflict = {
  kind: "text", labels: { current: "main", incoming: "topic", base: "1234567" },
  base: "a\nb\nc\nd\ne\n", current: "a\nB\nc\nd\nE\n", incoming: "a\nX\nc\nD\nY\n",
  result: MARKED, result_hash: "disk", stage_ids: STAGES,
  regions: [region("unchanged", 0, 1), region("conflict", 1, 2), region("unchanged", 2, 3), region("theirs", 3, 4), region("conflict", 4, 5)],
  auto_result: "a\nb\nc\nD\ne\n",
}
/** One conflict whose sides edit neighbouring lines, so they combine. */
const ADJACENT: FileConflict = {
  ...TWO, base: "a\nb\nc\nd\n", current: "a\nB\nc\nd\n", incoming: "a\nb\nC\nd\n", result: "a\nb\nc\nd\n",
  regions: [region("unchanged", 0, 1), region("conflict", 1, 3), region("unchanged", 3, 4)], auto_result: "a\nb\nc\nd\n",
}
const DELETED: FileConflict = { ...TWO, kind: "deleted_by_them", incoming: null, base: "a\n", current: "a\nb\n", regions: [], auto_result: null, stage_ids: { ...STAGES, incoming: null } }

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  retractWorkbench(KEY)
  document.body.replaceChildren()
  localStorage.clear()
})

function onlineStore(): AppStore {
  const store = createAppStore({
    fetch: async (path) => (path === EVENTS_PATH ? new Promise<Response>(() => undefined) : Response.json([])),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => "prompt",
    setTimeout: () => () => undefined,
  })
  store.setState({ connection: "online" })
  store.getState().openMerge(WORKTREE, PATH)
  return store
}

type Fakes = { conflict: ReturnType<typeof mock>; resolve: ReturnType<typeof mock>; read: ReturnType<typeof mock>; update: ReturnType<typeof mock> }

async function mount(conflict: FileConflict, resolve: (request: ResolveRequest) => Promise<void> = async () => undefined): Promise<{ store: AppStore } & Fakes> {
  const store = onlineStore()
  const text = conflict.result ?? ""
  const file: Document = { path: PATH, snapshot: { kind: "text", contents: text, hash: "h" }, draft: text, revision: 0, saving: false, issue: null, error: null }
  const fakes: Fakes = {
    conflict: mock(async (_path: string) => conflict),
    resolve: mock(resolve),
    read: mock(async () => undefined),
    update: mock(() => undefined),
  }
  const workbench = { documents: { [PATH]: file }, status: null, batch: { sequence: 0, moved: 0, paths: new Set(), git: false, all: false }, read: fakes.read, update: fakes.update, settle: async () => undefined }
  publishWorkbench(KEY, { worktree: {}, client: { worktreeId: WORKTREE.worktree, conflict: fakes.conflict, resolve: fakes.resolve }, workbench } as unknown as HostedWorkbench)
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
  await router.load()
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}><MergeTab id={ID} tab={TAB} shown focused /></StoreContext.Provider>
    </RouterContextProvider>
  ))
  const result = resultView()
  if (result) result.focus = () => undefined
  return { store, ...fakes }
}

function resultView(): EditorView | null {
  const content = document.querySelector<HTMLElement>(`[aria-label="Result of ${PATH}"]`)
  return content && EditorView.findFromDOM(content)
}

const resultText = () => resultView()!.state.sliceDoc()
const remaining = () => document.querySelector('[data-testid="merge-remaining"]')?.textContent

function button(scope: ParentNode, label: string): HTMLButtonElement {
  const found = [...scope.querySelectorAll<HTMLButtonElement>("button")].find(candidate => candidate.textContent === label || candidate.getAttribute("aria-label") === label)
  if (!found) throw new Error(`no ${label} button`)
  return found
}

/** The actions above conflict `number` in the pane titled `pane`. */
function conflictIn(pane: string, number: number): HTMLElement {
  const section = document.querySelector<HTMLElement>(`section[aria-label="${pane}"]`)!
  return section.querySelector<HTMLElement>(`[role="group"][aria-label="Conflict ${number}"]`)!
}

const click = (element: HTMLElement) => act(async () => element.click())

test("the Result starts from the automatic merge with every conflict open", async () => {
  await mount(TWO)
  expect(resultText()).toBe(TWO.auto_result!)
  expect(remaining()).toBe(remainingLabel(2))
  expect(conflictIn("Result", 1).textContent).toContain("Unresolved")
})

test.each<[string, [string, string][], string]>([
  ["Accept Incoming", [["Incoming", "Accept Incoming"]], "a\nX\nc\nD\ne\n"],
  ["Accept Current", [["Current", "Accept Current"]], "a\nB\nc\nD\ne\n"],
  ["Current, then Incoming, in click order", [["Current", "Accept Current"], ["Incoming", "Accept Incoming"]], "a\nB\nX\nc\nD\ne\n"],
  ["Accept Both from Incoming puts Incoming first", [["Incoming", ACCEPT_BOTH]], "a\nX\nB\nc\nD\ne\n"],
  ["accepting a side again takes it out", [["Current", "Accept Current"], ["Current", "Accept Current"]], TWO.auto_result!],
])("%s", async (_, clicks, expected) => {
  const { update } = await mount(TWO)
  for (const [pane, label] of clicks) await click(button(conflictIn(pane, 1), label))
  expect(resultText()).toBe(expected)
  expect(update).toHaveBeenLastCalledWith(PATH, expect.any(Function))
})

test("Accept Combination composes edits on neighbouring lines", async () => {
  await mount(ADJACENT)
  await click(button(conflictIn("Result", 1), ACCEPT_COMBINATION))
  expect(resultText()).toBe("a\nB\nC\nd\n")
  expect(conflictIn("Result", 1).textContent).toContain("Accepted Combination")
})

test("the counter follows accepts and hand edits", async () => {
  await mount(TWO)
  await click(button(conflictIn("Incoming", 1), "Accept Incoming"))
  expect(remaining()).toBe(remainingLabel(1))
  const view = resultView()!
  const at = view.state.doc.line(5).from
  await act(async () => view.dispatch({ changes: { from: at, to: at + 1, insert: "mine" }, userEvent: "input.type" }))
  expect(remaining()).toBe(remainingLabel(0))
  expect(conflictIn("Result", 2).textContent).toContain("Manually edited")
})

test("next and previous step through the open conflicts", async () => {
  await mount(TWO)
  const view = resultView()!
  const line = () => view.state.doc.lineAt(view.state.selection.main.head).number
  await click(button(document, "Next conflict"))
  expect(line()).toBe(2)
  await click(button(document, "Next conflict"))
  expect(line()).toBe(5)
  await click(button(document, "Next conflict"))
  expect(line()).toBe(2)
  await click(button(document, "Previous conflict"))
  expect(line()).toBe(5)
})

test("Reset Result puts the automatic merge back", async () => {
  await mount(TWO)
  await click(button(conflictIn("Current", 1), "Accept Current"))
  await click(button(document, RESET_RESULT))
  expect(resultText()).toBe(TWO.auto_result!)
  expect(remaining()).toBe(remainingLabel(2))
})

test("Complete Merge stages the Result and closes the tab", async () => {
  const { store, resolve, read } = await mount(TWO)
  await click(button(conflictIn("Incoming", 1), "Accept Incoming"))
  await click(button(conflictIn("Current", 2), "Accept Current"))
  await click(button(document, COMPLETE_MERGE))
  expect(resolve).toHaveBeenCalledWith({ path: PATH, contents: "a\nX\nc\nD\nE\n", expected: { stage_ids: STAGES, result_hash: "disk" }, stage: true })
  expect(read).toHaveBeenCalledWith(PATH, true)
  expect(store.getState().center.tabs[ID]).toBeUndefined()
})

test("Complete Merge with conflicts left asks first", async () => {
  const { resolve } = await mount(TWO)
  await click(button(document, COMPLETE_MERGE))
  expect(resolve).not.toHaveBeenCalled()
  const dialog = document.querySelector<HTMLElement>('[role="dialog"]')!
  expect(dialog.textContent).toContain(remainingLabel(2))
  await click(button(dialog, COMPLETE_MERGE))
  expect(resolve).toHaveBeenCalledTimes(1)
})

test("a stale conflict says so and reloads it, keeping the tab", async () => {
  const { store, conflict } = await mount(TWO, async () => { throw new WorkbenchError(409, "stale") })
  await click(button(conflictIn("Incoming", 1), "Accept Incoming"))
  await click(button(conflictIn("Incoming", 2), "Accept Incoming"))
  await click(button(document, COMPLETE_MERGE))
  expect(document.querySelector('[role="alert"]')?.textContent).toContain(STALE_TEXT)
  expect(store.getState().center.tabs[ID]).toBeDefined()
  await click(button(document, "Reload"))
  expect(conflict).toHaveBeenCalledTimes(2)
  expect(document.querySelector('[role="alert"]')).toBeNull()
})

test("a delete/modify conflict offers a choice of side", async () => {
  const { store, resolve } = await mount(DELETED)
  const dialog = document.querySelector<HTMLElement>('[role="dialog"]')!
  expect([...dialog.querySelectorAll("button")].map(found => found.textContent)).not.toContain(CHOICE_LABELS.incoming)
  await click(button(dialog, CHOICE_LABELS.delete))
  expect(resolve).toHaveBeenCalledWith({ path: PATH, choice: "delete", expected: { stage_ids: DELETED.stage_ids, result_hash: "disk" }, stage: true })
  expect(store.getState().center.tabs[ID]).toBeUndefined()
})
