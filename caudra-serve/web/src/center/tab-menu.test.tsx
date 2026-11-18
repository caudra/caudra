import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { CenterContext } from "#web/center/context"
import { HOME_TAB, DEFAULT_LAYOUT, tabId, worktreeKey, type CenterTab, type TabId } from "@/center/model"
import { TabActionItems, useTabBindings } from "#web/center/tab-menu"
import { emptySession } from "@/chat/reducer"
import { DropdownMenu, DropdownMenuContent, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import { EVENTS_PATH } from "@/events/stream"
import { EDITOR_KEYS, TAB_KEYS, type Keybinding } from "#web/lib/keybindings"
import { SELF_NODE } from "@/lib/node"
import { appRouter } from "#web/router"
import { createAppStore, StoreContext, type AppState, type AppStore } from "@/store"
import { publishWorkbench, retractWorkbench, type HostedWorkbench } from "#web/workbench/editors"
import { MINIMAP } from "#web/workbench/minimap-button"
import { WRAP } from "#web/workbench/wrap-button"

const WORKTREE = { node: SELF_NODE, worktree: "w1" }
const KEY = worktreeKey(WORKTREE)
const ROOT = "/repo"
const SESSION = "s1"
const CHANGED = "src/a.ts"
const OTHER = "b.ts"
const file = (path: string): CenterTab => ({ kind: "file", ...WORKTREE, path })
const SEPARATOR = "---"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  retractWorkbench(KEY)
  localStorage.clear()
  document.body.replaceChildren()
})

function setup(): AppStore {
  const store = createAppStore({
    fetch: async (path) => (path === EVENTS_PATH ? new Promise<Response>(() => undefined) : Response.json([])),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.setState({ connection: "online", sessions: { [SESSION]: emptySession(SESSION, ROOT) } } as unknown as Partial<AppState>)
  for (const tab of [file(CHANGED), file(OTHER)]) store.getState().openCenterTab(tab, { focus: true })
  const status = { staged: [], unstaged: [{ path: CHANGED, status: "M" }], untracked: [], conflicts: [] }
  publishWorkbench(KEY, { worktree: { root: ROOT }, client: {}, workbench: { documents: {}, status } } as unknown as HostedWorkbench)
  return store
}

async function openMenu(store: AppStore, id: TabId) {
  const router = appRouter(createMemoryHistory({ initialEntries: [`/sessions/${SESSION}`] }))
  await router.load()
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () =>
    root.render(
      <RouterContextProvider router={router}>
        <StoreContext.Provider value={store}>
          <CenterContext.Provider value={{ flat: false, host: () => document.createElement("div") }}>
            <DropdownMenu open>
              <DropdownMenuTrigger>Tab actions</DropdownMenuTrigger>
              <DropdownMenuContent>
                <TabActionItems id={id} group={DEFAULT_LAYOUT.activeGroup} kind="dropdown" />
              </DropdownMenuContent>
            </DropdownMenu>
          </CenterContext.Provider>
        </StoreContext.Provider>
      </RouterContextProvider>
    )
  )
}

function entries(): string[] {
  const menu = document.querySelector('[role="menu"]')!
  return [...menu.querySelectorAll('[role="menuitem"], [role="menuitemcheckbox"], [role="separator"], [data-slot="dropdown-menu-label"]')].map((element) => {
    if (element.getAttribute("role") === "separator") return SEPARATOR
    const hint = element.querySelector('[data-slot="dropdown-menu-shortcut"]')?.textContent
    const text = element.textContent!
    return hint ? `${text.slice(0, -hint.length)} (${hint})` : text
  })
}

const item = (label: string) => [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((element) => element.textContent!.startsWith(label))!

test("a file tab's menu shows its path and groups close, copy, files, editor, pin and split, with hints", async () => {
  const store = setup()
  await openMenu(store, tabId(file(CHANGED)))

  expect(entries()).toEqual([
    CHANGED,
    SEPARATOR,
    "Close tab (alt+w)",
    "Close others (2 tabs)",
    "Close to the right (1 tab)",
    "Close saved (3 tabs)",
    "Close all (3 tabs · alt+shift+w)",
    SEPARATOR,
    "Copy path (alt+shift+c)",
    "Copy relative path (mod+alt+shift+c)",
    SEPARATOR,
    "Reveal in Files",
    "Open changes",
    "Add to chat",
    SEPARATOR,
    `${WRAP} (${EDITOR_KEYS.wordWrap})`,
    MINIMAP,
    "Code intelligence",
    "Automatic completion",
    SEPARATOR,
    "Pin tab (alt+shift+p)",
    SEPARATOR,
    "Split right",
    "Split down",
    "Split left",
    "Split up",
  ])
})

test.each([WRAP, MINIMAP, "Code intelligence", "Automatic completion"])("%s in a file tab's menu turns the setting over for every editor", async (label) => {
  await openMenu(setup(), tabId(file(CHANGED)))
  const setting = () => [...document.querySelectorAll<HTMLElement>('[role="menuitemcheckbox"]')].find((element) => element.textContent!.startsWith(label))!
  const before = setting().getAttribute("aria-checked")

  await act(async () => setting().click())

  expect(setting().getAttribute("aria-checked")).not.toBe(before)
})

test("Open changes opens the file's working tree diff", async () => {
  const store = setup()
  await openMenu(store, tabId(file(CHANGED)))

  await act(async () => item("Open changes").click())

  expect(store.getState().center.tabs[tabId({ kind: "diff", ...WORKTREE, path: CHANGED, target: "working" })]).toBeDefined()
})

test("a chat's menu closes it like any tab, and notes that bulk closing skips pinned tabs", async () => {
  const store = setup()
  store.getState().pinCenterTab(tabId(file(OTHER)))
  await openMenu(store, HOME_TAB)

  expect(entries().slice(0, 8)).toEqual([
    "Close tab (alt+w)",
    "Close others (1 tab)",
    "Close to the right (1 tab)",
    "Close saved (2 tabs)",
    "Close all (2 tabs · alt+shift+w)",
    "Skips pinned tabs",
    SEPARATOR,
    "Pin tab (alt+shift+p)",
  ])
  await act(async () => item("Close all").click())

  expect(Object.keys(store.getState().center.tabs)).toEqual([tabId(file(OTHER))])
})

async function shortcut(store: AppStore, keys: string) {
  let bindings: Keybinding[] = []
  function Keys() {
    bindings = useTabBindings()
    return null
  }
  const root = createRoot(document.createElement("div"))
  mounted.push(root)
  await act(async () =>
    root.render(
      <StoreContext.Provider value={store}>
        <Keys />
      </StoreContext.Provider>
    )
  )
  await act(async () => bindings.find((binding) => binding.keys === keys)!.run!())
}

test("closing a pinned tab by key shows the pane's last unpinned tab instead", async () => {
  const store = setup()
  store.getState().pinCenterTab(tabId(file(OTHER)))
  await shortcut(store, TAB_KEYS.close)

  expect(store.getState().center.tabs[tabId(file(OTHER))]).toBeDefined()
  expect(store.getState().center.groups[DEFAULT_LAYOUT.activeGroup]!.active).toBe(tabId(file(CHANGED)))
})

test.each([
  ["pins", false, 1],
  ["unpins", true, undefined],
])("the pin key %s the shown tab", async (_, pinned, count) => {
  const store = setup()
  if (pinned) store.getState().pinCenterTab(tabId(file(OTHER)))
  await shortcut(store, TAB_KEYS.pin)

  expect(store.getState().center.groups[DEFAULT_LAYOUT.activeGroup]!.pinned).toBe(count)
})
