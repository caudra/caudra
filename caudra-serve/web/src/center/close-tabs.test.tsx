import { afterEach, expect, mock, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { CLOSE_TABS_ACTION, CLOSE_WITHOUT_SAVING, CLOSE_WITHOUT_SAVING_ACTION, CloseTabsDialog, useCloseTabs } from "@/center/close-tabs"
import { FIRST_CHAT_TAB, tabId, worktreeKey, type CenterTab, type TabId } from "@/center/model"
import { EVENTS_PATH } from "@/events/stream"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { appRouter } from "@/router"
import { createAppStore, StoreContext, terminalTab, type AppStore } from "@/store"
import { publishWorkbench, retractWorkbench, type HostedWorkbench } from "@/workbench/editors"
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
  return { path, snapshot: { kind: "text", contents: "saved", hash: "h1" }, draft, saving, issue: null, error: null }
}

function setup(): { store: AppStore; discard: ReturnType<typeof mock>; closeTerminal: ReturnType<typeof mock> } {
  const store = createAppStore({
    fetch: async (path) => (path === EVENTS_PATH ? new Promise<Response>(() => undefined) : Response.json([])),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const closeTerminal = mock(async (_id: number, _node?: NodeId) => undefined)
  store.setState({ connection: "online", closeTerminal, terminals: [{ id: 1, cwd: "/repo", command: COMMAND, exited: false }] })
  for (const tab of [TERMINAL, file(EDITED), file(SAVED), file(SAVING)]) store.getState().openCenterTab(tab)
  const discard = mock((_path: string) => undefined)
  const documents = { [EDITED]: draftOf(EDITED, "edited"), [SAVED]: draftOf(SAVED, "saved"), [SAVING]: draftOf(SAVING, "edited", true) }
  publishWorkbench(KEY, { worktree: {}, client: {}, workbench: { documents, close: discard } } as unknown as HostedWorkbench)
  return { store, discard, closeTerminal }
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

test("closing an edited file asks first, then drops its edits and its tab", async () => {
  const { store, discard } = setup()
  await close(store, file(EDITED))

  expect(document.body.textContent).toContain(CLOSE_WITHOUT_SAVING)
  expect(open(store)).toContain(tabId(file(EDITED)))
  await act(async () => button(CLOSE_WITHOUT_SAVING_ACTION).click())

  expect(discard).toHaveBeenCalledWith(EDITED)
  expect(open(store)).not.toContain(tabId(file(EDITED)))
})

test("clean tabs, a chat and one terminal close at once, and a file still saving stays", async () => {
  const { store, discard, closeTerminal } = setup()
  await close(store, FIRST_CHAT_TAB, file(SAVED), file(SAVING))
  await close(store, TERMINAL)

  expect(document.querySelector('[role="dialog"]')).toBeNull()
  expect(open(store).sort()).toEqual([tabId(TERMINAL), tabId(file(EDITED)), tabId(file(SAVING))].sort())
  expect(closeTerminal).toHaveBeenCalledWith(1, SELF_NODE)
  expect(discard).not.toHaveBeenCalled()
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
