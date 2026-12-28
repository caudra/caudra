import { afterEach, expect, mock, test } from "bun:test"
import { NetworkIcon, SquareTerminalIcon } from "lucide-react"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, useState } from "react"
import { createRoot, type Root } from "react-dom/client"

import { tabId, type ChatPlacement } from "@/center/model"
import { emptySession } from "@/chat/reducer"
import { contextAttachment } from "@/composer/draft"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { Project, ProjectSession } from "@/projects/api"
import { appRouter } from "#web/router"
import { createAppStore, StoreContext, useApp, type AppState, type AppStore } from "@/store"
import type { BrowserTab } from "./page"
import { ConsoleButton } from "./console-drawer"
import { pageFeed } from "./use-browser"
import { BROWSER_MENU, BrowserMenu, type MenuAction } from "./menu"
import type { ViewerKind } from "@/browser/schema"
import { attachmentsWaiting } from "@/sessions/send-to"
import { CLIENT, TEST_SPACES } from "@/test/spaces"
import { ADD_TO_SESSION, CHOOSE_SESSION, MAX_MENU_SESSIONS, useSessionPickerDialog } from "#web/sessions/send-to-session"
import { useSendTo } from "#web/sessions/use-send-to"
import { drawnWith } from "#web/test/drawn"

const ROOT = "/work/app"
const OPEN = { id: "open", title: "Fix the login form", cwd: ROOT, updated_at: 1 }
const OTHER = { id: "other", title: "Try the redesign", cwd: ROOT, updated_at: 2 }
const LATER = { id: "later", title: "Started in the terminal", cwd: ROOT, updated_at: 3 }
const PROJECT: Project = { id: "app", root: ROOT, name: "app", worktrees: null, sessions: [OPEN, OTHER] }
const TAB: BrowserTab = { kind: "browser", node: SELF_NODE, project: PROJECT.id, page: "page-1" }
const ID = tabId(TAB)
const WAITING = 2
const STARTED = "started"
const NESTED_ROOT = `${ROOT}/nested`
const NESTED: ProjectSession = { id: "nested", title: "Started in a nested repository", cwd: NESTED_ROOT, updated_at: 0 }
const NESTED_PROJECT: Project = { id: "nested", root: NESTED_ROOT, name: "nested", worktrees: null, sessions: [NESTED] }
const CROWD: ProjectSession[] = Array.from({ length: MAX_MENU_SESSIONS + 1 }, (_, index) => ({ id: `earlier-${index}`, title: `Earlier work ${index}`, cwd: ROOT, updated_at: index }))
const CROWDED: Project = { ...PROJECT, sessions: CROWD }

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const spy of [chooseView, findPorts, openDevtools]) spy.mockClear()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

const NO_DEVTOOLS = "DevTools is unavailable here."
const chooseView = mock((_kind: ViewerKind) => undefined)
const findPorts = mock(() => undefined)
const openDevtools = mock(() => undefined)
const ACTIONS: MenuAction[] = [
  { label: "Local ports…", icon: NetworkIcon, unavailable: null, run: findPorts },
  { label: "DevTools", icon: SquareTerminalIcon, unavailable: NO_DEVTOOLS, run: openDevtools }
]

const FEED = pageFeed()

function Harness() {
  const tab = useApp((state) => state.center.tabs[ID]) as BrowserTab
  const sendTo = useSendTo({ kind: "browser", tab: ID, node: tab.node, project: tab.project })
  const { choose, picker } = useSessionPickerDialog(sendTo)
  const [open, setOpen] = useState(false)
  return (
    <>
      <BrowserMenu tab={tab} sendTo={sendTo} choose={choose} view="dom" chooseView={chooseView} actions={ACTIONS}>
        <ConsoleButton inMenu feed={FEED} tab={ID} id="console" open={open} setOpen={setOpen} />
      </BrowserMenu>
      {picker}
      <output>{sendTo.target?.id}</output>
    </>
  )
}

async function mount(open: ProjectSession = OPEN, projects: Project[] = [PROJECT]) {
  const store: AppStore = createAppStore({
    fetch: () => new Promise<Response>(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const newSession = mock(async (_cwd: string, _model?: string, _node?: NodeId, _placement?: ChatPlacement): Promise<string | null> => STARTED)
  store.setState({ projectTree: projects, newSession, sessions: { [open.id]: { ...emptySession(open.id, open.cwd), title: open.title } } } as unknown as Partial<AppState>)
  store.getState().openCenterTab(TAB)
  const router = appRouter(createMemoryHistory({ initialEntries: [`/sessions/${open.id}`] }))
  await router.load()
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () =>
    root.render(
      <RouterContextProvider router={router}>
        <StoreContext.Provider value={store}>
          <Harness />
        </StoreContext.Provider>
      </RouterContextProvider>
    )
  )
  return { store, container, newSession, target: () => container.querySelector("output")!.textContent }
}

const sendTo = () => document.querySelector<HTMLElement>(`[aria-label^="${ADD_TO_SESSION}"]`)!

async function openMenu() {
  const menu = document.querySelector<HTMLElement>(`[aria-label="${BROWSER_MENU}"]`)!
  await act(async () => menu.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0 })))
}

function menuItem(name: string) {
  return [...document.querySelectorAll<HTMLElement>('[role="menuitemradio"], [role="menuitem"]')].find(
    (node) => node.getAttribute("aria-label") === name || node.textContent?.startsWith(name)
  )
}

async function select(item: HTMLElement) {
  await act(async () => item.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, key: "Enter" })))
}

async function openSendTo() {
  await openMenu()
  await act(async () => sendTo().dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, key: "ArrowRight" })))
}

async function choose(name: string) {
  await openSendTo()
  const item = menuItem(name)
  expect(item).toBeDefined()
  await select(item!)
}

test("a listing that moves no more than a session's time leaves the browser menu as it was", async () => {
  const { store, container } = await mount()
  const before = drawnWith(container, Harness)

  await act(async () => store.setState({ projectTree: [{ ...PROJECT, sessions: [OPEN, { ...OTHER, updated_at: OTHER.updated_at + 1 }] }] }))

  expect(drawnWith(container, Harness)).toBe(before)
})

test("a browser tab adds to the open chat until a session is chosen for it, from the menu or the picker", async () => {
  const { store, target } = await mount()
  expect(target()).toBe(OPEN.id)
  await openSendTo()
  expect(sendTo().getAttribute("aria-label")).toBe(`${ADD_TO_SESSION}, ${OPEN.title}`)
  await act(async () => document.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, key: "Escape" })))

  await choose(OTHER.title)
  expect(target()).toBe(OTHER.id)
  expect(store.getState().center.tabs[ID]).toEqual({ ...TAB, target: OTHER.id })

  await choose(CHOOSE_SESSION)
  const row = document.querySelector<HTMLElement>(`[role="option"][data-session-id="${OPEN.id}"]`)!
  await act(async () => row.click())
  expect(target()).toBe(OPEN.id)
  expect(store.getState().center.tabs[ID]).toEqual({ ...TAB, target: OPEN.id })
})

test("the menu counts the attachments waiting in each session's draft", async () => {
  const { store } = await mount()
  const attachments = Array.from({ length: WAITING }, (_, index) => contextAttachment({ label: `#save ${index}`, text: "Save" }))
  act(() => store.getState().setDraft(OTHER.id, { text: "", attachments }))

  await choose(`${OTHER.title}, ${attachmentsWaiting(WAITING)}`)
  expect(store.getState().center.tabs[ID]).toEqual({ ...TAB, target: OTHER.id })
})

test("the menu lists the sessions the event stream told the project gained", async () => {
  const { store } = await mount()
  act(() => store.getState().hearProjects(SELF_NODE, [{ ...PROJECT, sessions: [...PROJECT.sessions, LATER] }]))

  await choose(LATER.title)
  expect(store.getState().center.tabs[ID]).toEqual({ ...TAB, target: LATER.id })
})

test.each<[string, ProjectSession, Project[] | null]>([
  ["started in a repository nested in the tab's project, once that repository is listed apart", NESTED, [CROWDED, NESTED_PROJECT]],
  ["older than every session the menu has room for", CROWD[0]!, null],
])("the menu offers the open chat %s", async (_, open, heard) => {
  const { store, target } = await mount(open, [CROWDED])
  if (heard !== null) act(() => store.getState().hearProjects(SELF_NODE, heard))

  expect(target()).toBe(open.id)
  await choose(open.title)
  expect(store.getState().center.tabs[ID]).toEqual({ ...TAB, target: open.id })
})

test.each([
  ["the project", PROJECT, PROJECT.name, undefined],
  ["the project and names its space", { ...PROJECT, spaces: [CLIENT] }, `Client · ${PROJECT.name}`, CLIENT],
])("New session starts a chat in %s, and the tab adds to it from then on", async (_, project, place, space) => {
  const { store, newSession } = await mount(OPEN, [project])
  act(() => store.setState({ spaces: TEST_SPACES }))
  act(() => store.getState().setBrowserTarget(ID, OTHER.id))

  await choose(`New session in ${place}`)
  expect(newSession.mock.calls).toEqual([[ROOT, undefined, SELF_NODE, "tab"]])
  expect(store.getState().center.tabs[ID]).toEqual({ ...TAB, target: STARTED })
  expect(store.getState().targetSessions[STARTED]!.space).toBe(space)
})

test("the browser menu switches the view", async () => {
  await mount()
  await openMenu()
  expect(menuItem("DOM view")!.getAttribute("aria-checked")).toBe("true")
  await select(menuItem("Screencast")!)
  expect(chooseView.mock.calls).toEqual([["screencast"]])
})

test("the console can be toggled from the browser menu", async () => {
  await mount()
  const label = "Console, 0 errors, 0 warnings"
  for (const expanded of [false, true]) {
    await openMenu()
    const toggle = menuItem(label)!
    expect(toggle.getAttribute("aria-expanded")).toBe(String(expanded))
    await select(toggle)
    expect(menuItem(label)).toBeUndefined()
  }
})

test("a menu action runs, and one that cannot act names why instead", async () => {
  await mount()
  await openMenu()
  const devtools = menuItem("DevTools")!
  expect(devtools.getAttribute("aria-disabled")).toBe("true")
  expect(document.getElementById(devtools.getAttribute("aria-describedby")!)!.textContent).toBe(NO_DEVTOOLS)
  await select(devtools)
  expect(openDevtools).not.toHaveBeenCalled()
  await openMenu()
  await select(menuItem("Local ports…")!)
  expect(findPorts).toHaveBeenCalledTimes(1)
})
