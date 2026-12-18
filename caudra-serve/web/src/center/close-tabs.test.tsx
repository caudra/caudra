import { afterEach, expect, mock, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { CHANGES_LOST, CLOSE_TABS_ACTION, CloseTabsDialog, DONT_SAVE, SAVE, useCloseTabs } from "#web/center/close-tabs"
import { HOME_TAB, tabId, worktreeKey, type CenterTab, type TabId } from "@/center/model"
import { EVENTS_PATH } from "@/events/stream"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { appRouter } from "#web/router"
import { createAppStore, StoreContext, terminalTab, type AppStore } from "@/store"
import { publishWorkbench, retractWorkbench, type HostedWorkbench } from "#web/workbench/editors"
import type { Document } from "@/workbench/model"

const WORKTREE = { node: SELF_NODE, worktree: "w1" }
const KEY = worktreeKey(WORKTREE)
const EDITED = "edited.ts"
const SAVED = "saved.ts"
const SAVING = "saving.ts"
const file = (path: string): CenterTab => ({ kind: "file", ...WORKTREE, path })
const TERMINAL = terminalTab(1, SELF_NODE)
const CLOSE = "close"
const CANCEL = "Cancel"
const HOME = "/"
const COMMAND = "vim"
const DRAFT = "draft"
const UNTITLED_1 = "Untitled-1"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  retractWorkbench(KEY)
  document.body.replaceChildren()
})

function draftOf(path: string, draft: string, saving = false): Document {
  return { path, snapshot: { kind: "text", contents: "saved", hash: "h1" }, draft, revision: 0, saving, issue: null, error: null }
}

function setup(saves = true): { store: AppStore; discard: ReturnType<typeof mock>; save: ReturnType<typeof mock>; closeTerminal: ReturnType<typeof mock> } {
  const store = createAppStore({
    fetch: async (path) => (path === EVENTS_PATH ? new Promise<Response>(() => undefined) : Response.json([])),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const closeTerminal = mock(async (_id: number, _node?: NodeId) => null)
  store.setState({ connection: "online", closeTerminal, terminals: [{ id: 1, cwd: "/repo", command: COMMAND, exited: false }] })
  for (const tab of [TERMINAL, file(EDITED), file(SAVED), file(SAVING)]) store.getState().openCenterTab(tab)
  const discard = mock((_path: string) => undefined)
  const documents = { [EDITED]: draftOf(EDITED, "edited"), [SAVED]: draftOf(SAVED, "saved"), [SAVING]: draftOf(SAVING, "edited", true) }
  const save = mock(async (_path: string) => saves)
  publishWorkbench(KEY, { worktree: {}, client: {}, workbench: { documents, close: discard, save } } as unknown as HostedWorkbench)
  return { store, discard, save, closeTerminal }
}

function Harness({ ids }: { ids: TabId[] }) {
  const close = useCloseTabs()
  return (
    <>
      <button onClick={() => close(ids)}>{CLOSE}</button>
      <CloseTabsDialog />
    </>
  )
}

async function close(store: AppStore, ...tabs: (CenterTab | TabId)[]) {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () =>
    root.render(
      <RouterContextProvider router={appRouter(createMemoryHistory({ initialEntries: [HOME] }))}>
        <StoreContext.Provider value={store}>
          <Harness ids={tabs.map((tab) => (typeof tab === "string" ? tab : tabId(tab)))} />
        </StoreContext.Provider>
      </RouterContextProvider>
    )
  )
  await act(async () => container.querySelector("button")!.click())
}

const button = (text: string) => [...document.querySelectorAll("button")].find((element) => element.textContent === text)!
const open = (store: AppStore) => Object.keys(store.getState().center.tabs)

test("closing an edited file asks first, then Don't save drops its edits and its tab", async () => {
  const { store, discard } = setup()
  await close(store, file(EDITED))

  expect(document.body.textContent).toContain(`Save changes to ${EDITED}?`)
  expect(document.body.textContent).toContain(CHANGES_LOST)
  expect(open(store)).toContain(tabId(file(EDITED)))
  await act(async () => button(DONT_SAVE).click())

  expect(discard).toHaveBeenCalledWith(EDITED)
  expect(open(store)).not.toContain(tabId(file(EDITED)))
})

test("clean tabs and one terminal close at once, while a file still saving and Home stay", async () => {
  const { store, discard, closeTerminal } = setup()
  await close(store, HOME_TAB, file(SAVED), file(SAVING))
  await close(store, TERMINAL)

  expect(document.querySelector('[role="dialog"]')).toBeNull()
  expect(open(store).sort()).toEqual([HOME_TAB, tabId(TERMINAL), tabId(file(EDITED)), tabId(file(SAVING))].sort())
  expect(closeTerminal).toHaveBeenCalledWith(1, SELF_NODE)
  expect(discard).not.toHaveBeenCalled()
})

test("closing several tabs asks before discarding a private chat", async () => {
  const { store } = setup()
  const id = store.getState().incognito.start({ node: SELF_NODE, cwd: "/repo", sends: false })
  const tab = { kind: "incognito", id } as const
  store.getState().openCenterTab(tab)
  await close(store, tab, file(SAVED))
  expect(document.body.textContent).toContain("discard 1 incognito chat")
  await act(async () => button(CANCEL).click())
  expect(store.getState().incognito.getState()[id]).toBeDefined()
})

test("closing a terminal among several tabs asks, and Cancel closes nothing", async () => {
  const { store, closeTerminal } = setup()
  const before = open(store)
  await close(store, TERMINAL, file(SAVED), file(EDITED))

  expect(document.body.textContent).toContain("Close 3 tabs?")
  expect(document.body.textContent).toContain(`Unsaved edits to ${EDITED} will be lost.`)
  expect(document.body.textContent).toContain(`1 terminal (${COMMAND}) and the programs in it will end.`)
  await act(async () => button(CANCEL).click())

  expect(open(store)).toEqual(before)
  expect(closeTerminal).not.toHaveBeenCalled()
  expect(store.getState().closingTabs).toBeNull()
})

test.each([
  ["an unsaved file", file(EDITED), EDITED],
  ["a terminal", TERMINAL, COMMAND],
])("clicking %s the dialog names closes it and focuses the tab", async (_, tab, name) => {
  const { store, closeTerminal, discard } = setup()
  store.getState().focusCenterTab(tabId(file(SAVED)))
  await close(store, TERMINAL, file(EDITED))
  const link = [...document.querySelectorAll('[data-testid="jump"]')].find((element) => element.textContent === name) as HTMLElement
  await act(async () => link.click())

  expect(store.getState().closingTabs).toBeNull()
  expect(document.querySelector('[role="dialog"]')).toBeNull()
  const { center } = store.getState()
  expect(center.groups[center.activeGroup]!.active).toBe(tabId(tab))
  expect(closeTerminal).not.toHaveBeenCalled()
  expect(discard).not.toHaveBeenCalled()
})

test("confirming closes every tab the dialog named", async () => {
  const { store, closeTerminal } = setup()
  await close(store, TERMINAL, file(SAVED))
  await act(async () => button(CLOSE_TABS_ACTION).click())

  expect(closeTerminal).toHaveBeenCalledWith(1, SELF_NODE)
  expect(open(store)).not.toContain(tabId(file(SAVED)))
})

test.each([
  ["saved, closes the tab", true],
  ["refused, keeps the tab and shows it", false],
])("Save writes the edited file and, %s", async (_, saves) => {
  const { store, save, discard } = setup(saves)
  store.getState().focusCenterTab(tabId(file(SAVED)))
  await close(store, file(EDITED))
  await act(async () => button(SAVE).click())

  expect(save).toHaveBeenCalledWith(EDITED)
  expect(store.getState().closingTabs).toBeNull()
  const { center } = store.getState()
  expect(open(store).includes(tabId(file(EDITED)))).toBe(!saves)
  if (!saves) {
    expect(center.groups[center.activeGroup]!.active).toBe(tabId(file(EDITED)))
    expect(discard).not.toHaveBeenCalled()
  }
})

function untitledWith(store: AppStore, text: string) {
  store.getState().openUntitled()
  const [tab] = Object.values(store.getState().center.tabs).flatMap((tab) => (tab.kind === "untitled" ? [tab] : []))
  store.getState().untitled.set(tab!.nonce, text)
  return { id: tabId(tab!), nonce: tab!.nonce }
}

test("an empty untitled file closes without asking", async () => {
  const { store } = setup()
  const { id } = untitledWith(store, "")
  await close(store, id)

  expect(document.querySelector('[role="dialog"]')).toBeNull()
  expect(open(store)).not.toContain(id)
})

test("Save on an untitled file asks where, and closes the tab once saved", async () => {
  const { store } = setup()
  const { id } = untitledWith(store, DRAFT)
  await close(store, id)

  expect(document.body.textContent).toContain(`Save changes to ${UNTITLED_1}?`)
  await act(async () => button(SAVE).click())

  expect(store.getState().savingAs).toEqual({ id, close: true })
  expect(open(store)).toContain(id)
})

test("closing several tabs names untitled files with text among the edits lost", async () => {
  const { store } = setup()
  const { id, nonce } = untitledWith(store, DRAFT)
  await close(store, id, file(EDITED))

  expect(document.body.textContent).toContain(`Unsaved edits to ${EDITED}, ${UNTITLED_1} will be lost.`)
  await act(async () => button(CLOSE_TABS_ACTION).click())

  expect(open(store)).not.toContain(id)
  expect(store.getState().untitled.text(nonce)).toBe("")
})
