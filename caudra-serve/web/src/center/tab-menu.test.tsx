import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { CenterContext } from "#web/center/context"
import { HOME_TAB, DEFAULT_LAYOUT, tabId, worktreeKey, type CenterTab, type TabId } from "@/center/model"
import { newChatTab, TabActionItems, useTabBindings } from "#web/center/tab-menu"
import { emptySession } from "@/chat/reducer"
import { DropdownMenu, DropdownMenuContent, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import { EVENTS_PATH } from "@/events/stream"
import { EDITOR_KEYS, TAB_KEYS, type Keybinding } from "#web/lib/keybindings"
import { SELF_NODE } from "@/lib/node"
import { offerAttach } from "@/media/editors"
import { UNTITLED } from "@/sessions/send-to"
import { ADD_TO_SESSION } from "#web/sessions/send-to-session"
import { appRouter } from "#web/router"
import { createAppStore, StoreContext, type AppState, type AppStore } from "@/store"
import { RELEASE } from "@/test/spaces"
import { publishWorkbench, retractWorkbench, type HostedWorkbench } from "#web/workbench/editors"
import { COMPARE_LABELS } from "#web/workbench/compare-selection"
import { SHORT_HASH } from "@/workbench/model"
import { MINIMAP } from "#web/workbench/minimap-button"
import { WRAP } from "#web/workbench/wrap-button"

const WORKTREE = { node: SELF_NODE, worktree: "w1" }
const KEY = worktreeKey(WORKTREE)
const ROOT = "/repo"
const SESSION = "s1"
const CHANGED = "src/a.ts"
const OTHER = "b.ts"
const DRAWING = "flow.excalidraw"
const COMMIT = "0123456789abcdef0123456789abcdef01234567"
const file = (path: string): CenterTab => ({ kind: "file", ...WORKTREE, path })
const SEPARATOR = "---"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  closeMenus()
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

const closeMenus = () => { for (const root of mounted.splice(0)) act(() => root.unmount()) }

const item = (label: string) => [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((element) => element.textContent!.startsWith(label))!

test("a file tab's menu shows its path and groups close, copy, files, editor, pin and split, with hints", async () => {
  const store = setup()
  await openMenu(store, tabId(file(CHANGED)))

  expect(entries()).toEqual([
    CHANGED,
    SEPARATOR,
    "Close tab (alt+w)",
    "Close others (1 tab)",
    "Close to the right (1 tab)",
    "Close saved (2 tabs)",
    "Close all (2 tabs · alt+shift+w)",
    SEPARATOR,
    "Copy path (alt+shift+c)",
    "Copy relative path (mod+alt+shift+c)",
    SEPARATOR,
    "Reveal in Files",
    "Open changes",
    `${ADD_TO_SESSION}${UNTITLED}`,
    SEPARATOR,
    COMPARE_LABELS.select,
    COMPARE_LABELS.withRevision,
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

test("a new chat tab offers where the focused chat works, but no place while a space is picked", () => {
  const store = setup()
  store.setState({ activeSessionId: SESSION })
  const tab = { kind: "chat-new" as const, nonce: expect.any(String) }
  expect(newChatTab(store.getState())).toEqual({ ...tab, node: SELF_NODE, cwd: ROOT })

  store.setState({ space: RELEASE })
  expect(newChatTab(store.getState())).toEqual(tab)
})

/** Adds through the tab menu's Add to session to the session the test opens. */
async function addToSession() {
  await act(async () => item(ADD_TO_SESSION).dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, key: "ArrowRight" })))
  const session = document.querySelector<HTMLElement>(`[role="menuitem"][data-session-id="${SESSION}"]`)!
  await act(async () => session.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, key: "Enter" })))
  await act(async () => { await Promise.resolve() })
}

test("Add to session in a file tab's menu adds a mention of the file, and in a drawing's tab adds the drawing as its toolbar does", async () => {
  const store = setup()
  const attachments = () => store.getState().drafts[SESSION]?.attachments ?? []
  const drawingTab = tabId(file(OTHER))
  const drawingAttached: string[] = []
  const withdraw = offerAttach(drawingTab, async () => (drawingAttached.push(drawingTab), null))
  await openMenu(store, tabId(file(CHANGED)))
  await addToSession()
  closeMenus()
  await openMenu(store, drawingTab)
  await addToSession()
  withdraw()

  expect(attachments()).toMatchObject([{ name: CHANGED }])
  expect(drawingAttached).toEqual([drawingTab])
})

test("Add to session in a drawing's tab waits until the drawing offers its picture, and adds no mention of the file meanwhile", async () => {
  const store = setup()
  const attachments = () => store.getState().drafts[SESSION]?.attachments ?? []
  const drawing = file(DRAWING)
  const attached: string[] = []
  store.getState().openCenterTab(drawing, { focus: true })
  await openMenu(store, tabId(drawing))
  const loading = item(ADD_TO_SESSION) === undefined
  closeMenus()
  const withdraw = offerAttach(tabId(drawing), async () => (attached.push(DRAWING), null))
  await openMenu(store, tabId(drawing))
  await addToSession()
  withdraw()

  expect([loading, attachments(), attached]).toEqual([true, [], [DRAWING]])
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

test("a file tab selected for compare opens as the old side of a diff from another file tab", async () => {
  const store = setup()
  await openMenu(store, tabId(file(OTHER)))
  await act(async () => item(COMPARE_LABELS.select).click())
  closeMenus()
  await openMenu(store, tabId(file(CHANGED)))

  await act(async () => item(COMPARE_LABELS.withSelected).click())

  expect(Object.values(store.getState().center.tabs).find((tab) => tab.kind === "diff")).toMatchObject({ path: CHANGED, target: "compare", from: OTHER, label: "b.ts (Working tree) ↔ a.ts (Working tree)" })
})

test("a commit's diff tab selects its file at the commit, and Compare with revision asks for the revision", async () => {
  const store = setup()
  const diff: CenterTab = { kind: "diff", ...WORKTREE, path: CHANGED, target: "commit", revision: COMMIT }
  store.getState().openCenterTab(diff, { focus: true })
  await openMenu(store, tabId(diff))

  await act(async () => item(COMPARE_LABELS.select).click())
  expect(store.getState().compareSelection).toMatchObject({ path: CHANGED, rev: COMMIT, label: `a.ts (${COMMIT.slice(0, SHORT_HASH)})` })

  closeMenus()
  await openMenu(store, tabId(diff))
  await act(async () => item(COMPARE_LABELS.withRevision).click())
  expect(store.getState().comparingRevision).toMatchObject({ path: CHANGED, rev: COMMIT, kind: "file" })
})

test("Home's menu offers no close, pin or split of its own, and bulk closing skips the pinned tabs", async () => {
  const store = setup()
  store.getState().pinCenterTab(tabId(file(OTHER)))
  await openMenu(store, HOME_TAB)

  expect(entries()).toEqual([
    "Close others (1 tab)",
    "Close to the right (1 tab)",
    "Close saved (1 tab)",
    "Close all (1 tab · alt+shift+w)",
    "Skips pinned tabs",
  ])
  await act(async () => item("Close all").click())

  expect(Object.keys(store.getState().center.tabs).sort()).toEqual([HOME_TAB, tabId(file(OTHER))].sort())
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
  ["pins", false, 2],
  ["unpins", true, 1],
])("the pin key %s the shown tab", async (_, pinned, count) => {
  const store = setup()
  if (pinned) store.getState().pinCenterTab(tabId(file(OTHER)))
  await shortcut(store, TAB_KEYS.pin)

  expect(store.getState().center.groups[DEFAULT_LAYOUT.activeGroup]!.pinned).toBe(count)
})
