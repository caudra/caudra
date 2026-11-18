import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { act } from "react"

import { tabId, worktreeKey, type CenterTab } from "@/center/model"
import { SELF_NODE } from "@/lib/node"
import { terminalTab, type AppStore } from "@/store"
import { publishWorkbench, retractWorkbench, type HostedWorkbench } from "./editors"
import type { Document } from "@/workbench/model"
import { NO_OPEN_EDITORS, OPEN_EDITORS_SPLIT, WithOpenEditors } from "./open-editors"
import { mountInApp, unmountAll } from "./source-control/testing"

const WORKTREE = { node: SELF_NODE, worktree: "w1" }
const KEY = worktreeKey(WORKTREE)
const EDITED = "a.ts"
const CLEAN = "b.ts"
const MERGED = "c.ts"
const PINNED = "d.ts"
const STORED_SPLIT = `react-resizable-panels:${OPEN_EDITORS_SPLIT}`
const SAVED_SIZE = 50
const BODY = "files body"
const file = (path: string): CenterTab => ({ kind: "file", ...WORKTREE, path })
const document = (path: string, draft: string): Document => ({ path, snapshot: { kind: "text", contents: "saved", hash: "h" }, draft, revision: 0, saving: false, issue: null, error: null })

let media: ReturnType<typeof spyOn> | undefined

afterEach(() => {
  unmountAll()
  retractWorkbench(KEY)
  media?.mockRestore()
  media = undefined
  localStorage.clear()
})

function host(documents: Document[]) {
  const save = mock(async (_path: string) => undefined)
  const workbench = { documents: Object.fromEntries(documents.map(document => [document.path, document])), save, close: () => undefined }
  publishWorkbench(KEY, { worktree: { id: WORKTREE.worktree, root: "/repo", node: SELF_NODE }, client: {}, workbench } as unknown as HostedWorkbench)
  return save
}

async function mount(phone: boolean, open: (store: AppStore) => void = () => undefined) {
  media = spyOn(window, "matchMedia").mockImplementation(query => ({ matches: phone, media: query, addEventListener: () => {}, removeEventListener: () => {} }) as unknown as MediaQueryList)
  return mountInApp(<WithOpenEditors><p>{BODY}</p></WithOpenEditors>, open)
}

const header = () => globalThis.document.querySelector<HTMLButtonElement>("button[aria-expanded]")!
const rows = () => [...globalThis.document.querySelectorAll<HTMLElement>('[role="option"]')]
const row = (path: string) => rows().find(element => element.title === path)!
const button = (label: string) => globalThis.document.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`)!

test("files, diffs and merges list by pane in tab order, without chat, terminal or graph tabs", async () => {
  await mount(true, store => {
    const state = store.getState()
    state.openFile(WORKTREE, EDITED, { keep: true })
    state.openCenterTab(terminalTab(1, SELF_NODE))
    state.openGraph(WORKTREE)
    state.openDiff(WORKTREE, CLEAN, "working", { keep: true })
    state.openMerge(WORKTREE, MERGED)
    state.splitCenterTab(tabId(file(EDITED)), "main", "right")
  })

  const groups = [...globalThis.document.querySelectorAll('[role="group"]')].map(group => [group.getAttribute("aria-label"), [...group.querySelectorAll<HTMLElement>('[role="option"]')].map(option => option.title)])
  expect(groups).toEqual([["Group 1", [CLEAN, MERGED]], ["Group 2", [EDITED]]])
})

test("closing the last tab says so, and the files stay under it", async () => {
  const { store } = await mount(true, store => store.getState().openFile(WORKTREE, EDITED, { keep: true }))
  await act(async () => store.getState().dropCenterTab(tabId(file(EDITED))))

  expect(globalThis.document.body.textContent).toContain(NO_OPEN_EDITORS)
  expect(globalThis.document.body.textContent).toContain(BODY)
})

test("an edited file shows its dot and the count beside the title", async () => {
  host([document(EDITED, "edited"), document(CLEAN, "saved")])
  await mount(true, store => {
    store.getState().openFile(WORKTREE, EDITED, { keep: true })
    store.getState().openFile(WORKTREE, CLEAN, { keep: true })
  })

  expect(row(EDITED).querySelector('[aria-label="Unsaved changes"]')).not.toBeNull()
  expect(row(CLEAN).querySelector('[aria-label="Unsaved changes"]')).toBeNull()
  expect(header().textContent).toBe("Open Editors1 unsaved")
})

test("a click shows the tab, and on a phone switches to the chat panel", async () => {
  const { store, router } = await mount(true, store => {
    store.getState().openFile(WORKTREE, EDITED, { keep: true })
    store.getState().openFile(WORKTREE, CLEAN, { keep: true })
  })
  await act(() => router.navigate({ to: "/", search: { panel: "files" } } as never))

  await act(async () => row(EDITED).click())

  expect(store.getState().center.groups.main!.active).toBe(tabId(file(EDITED)))
  expect((router.state.location.search as { panel?: string }).panel).toBe("chat")
})

test("closing an edited file asks first", async () => {
  host([document(EDITED, "edited")])
  const { store } = await mount(true, store => store.getState().openFile(WORKTREE, EDITED, { keep: true }))

  await act(async () => button(`Close ${EDITED}`).click())

  expect(store.getState().closingTabs).not.toBeNull()
  expect(store.getState().center.tabs[tabId(file(EDITED))]).toBeDefined()
})

test("Save all saves edited files and leaves a merge result to Complete Merge", async () => {
  const save = host([document(EDITED, "edited"), document(CLEAN, "saved"), document(MERGED, "merged")])
  await mount(true, store => {
    store.getState().openFile(WORKTREE, EDITED, { keep: true })
    store.getState().openFile(WORKTREE, CLEAN, { keep: true })
    store.getState().openMerge(WORKTREE, MERGED)
  })

  await act(async () => button("Save all").click())

  expect(save.mock.calls).toEqual([[EDITED]])
})

test("Close saved keeps edited and pinned tabs", async () => {
  host([document(EDITED, "edited"), document(CLEAN, "saved")])
  const { store } = await mount(true, store => {
    for (const path of [EDITED, CLEAN, PINNED]) store.getState().openFile(WORKTREE, path, { keep: true })
    store.getState().pinCenterTab(tabId(file(PINNED)))
  })

  await act(async () => button("Close saved").click())

  const files = Object.values(store.getState().center.tabs).flatMap(tab => tab.kind === "file" ? [tab.path] : [])
  expect(files.sort()).toEqual([EDITED, PINNED])
})

test.each([
  [false, true, "false"],
  [true, false, "false"],
  [true, true, "true"],
])("Open Editors starts open only on a phone with editor tabs (phone %p, tabs %p, open %p)", async (phone, tabs, expanded) => {
  await mount(phone, store => { if (tabs) store.getState().openFile(WORKTREE, EDITED, { keep: true }) })

  expect(header().getAttribute("aria-expanded")).toBe(expanded)
})

test("a stored split comes back", async () => {
  localStorage.setItem(STORED_SPLIT, JSON.stringify({ "open-editors": SAVED_SIZE, "files-body": 100 - SAVED_SIZE }))
  await mount(false)

  expect(globalThis.document.querySelector<HTMLElement>('[data-panel][id="open-editors"]')!.style.flexGrow).toBe(String(SAVED_SIZE))
})
