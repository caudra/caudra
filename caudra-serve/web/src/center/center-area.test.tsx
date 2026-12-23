import { afterEach, expect, jest, mock, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { Tab } from "@/browser/schema"
import { attachmentsWaiting } from "@/sessions/send-to"
import { CenterArea } from "#web/center/center-area"
import { endDrag, startFilesDrag, type DraggedFiles } from "#web/center/dnd"
import { MENTION_DROP } from "#web/center/mention-drop"
import { activeTab, chatTab, chatTabId, groupOrder, HOME_TAB, tabId } from "@/center/model"
import { sessionTitle } from "#web/chat/chat-pane"
import { emptySession, reduce } from "@/chat/reducer"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { contextAttachment } from "@/composer/draft"
import type { BrowserNews } from "@/events/stream"
import { drawnWith } from "#web/test/drawn"
import { ALL_TABS, TAB_SWITCHER } from "#web/lib/menu-labels"
import { LONG_PRESS_MS } from "#web/lib/long-press"
import { SELF_NODE } from "@/lib/node"
import { appRouter } from "#web/router"
import { createAppStore, StoreContext, terminalTab, type AppStore, type ServerInfo } from "@/store"

const FIRST = terminalTab(1, SELF_NODE)
const SECOND = terminalTab(2, SELF_NODE)
const PANE = '[data-testid="center-pane"]'
const TAB = '[role="tab"]'
const TAB_MENU = '[data-slot="context-menu-content"]'
const SIGN_IN = '[data-testid="sign-in"]'
const SERVER_SUMMARY = '[data-testid="server-summary"]'
const INFO: ServerInfo = { version: "0.3.0", pid: 42, started_at: "2026-11-25T00:00:00Z", ephemeral: false }
const SESSION = "s1"
const OTHER = "s2"
const DIR = "/project"
const PINNED = '[data-testid="pinned-tabs"]'
const UNPIN = '[data-testid="unpin-tab"]'
const MIDDLE = 1
const CHAT = '[data-testid="chat"]'
const PANEL_TOGGLE = '[aria-label="Open right panel"]'
const LONG_TITLE = "Find why the nightly release job uploads its artifacts twice and stop the second upload"
const TITLE_INPUT = 'input[aria-label="Session title"]'
const TAB_ACTIONS = "Tab actions"
const NEW_TAB = "New tab"
const PANE_DROP = '[data-testid="pane-drop-target"]'
const DROP_OVERLAY = '[data-testid="drop-overlay"]'
const WORKTREE = { node: SELF_NODE, worktree: "w1" }
const PANE_SIZE = 100
const PANE_CENTER = { clientX: PANE_SIZE / 2, clientY: PANE_SIZE / 2 }
const PANE_RIGHT = { clientX: PANE_SIZE - 1, clientY: PANE_SIZE / 2 }

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  act(endDrag)
  for (const root of mounted.splice(0)) act(() => root.unmount())
  jest.useRealTimers()
  document.body.replaceChildren()
})

function signedOutStore(): AppStore {
  const store = createAppStore({
    fetch: async () => Response.json([]),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.setState({ connection: "signed-out" })
  store.getState().openCenterTab(FIRST)
  store.getState().openCenterTab(SECOND)
  return store
}

async function mount(store: AppStore, flat = false, path = "/") {
  const router = appRouter(createMemoryHistory({ initialEntries: [path] }))
  await router.load()
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () =>
    root.render(
      <RouterContextProvider router={router}>
        <StoreContext.Provider value={store}>
          <TooltipProvider>
            <CenterArea flat={flat} />
          </TooltipProvider>
        </StoreContext.Provider>
      </RouterContextProvider>
    )
  )
  return container
}

const tabNames = (pane: Element) => [...pane.querySelectorAll(TAB)].map((tab) => tab.getAttribute("aria-label") ?? tab.textContent)

test("one pane shows its tabs, and only the chosen one's content", async () => {
  await mount(signedOutStore())

  const panes = document.querySelectorAll(PANE)
  expect(panes).toHaveLength(1)
  expect(tabNames(panes[0]!)).toEqual(["Home", "Terminal", "Terminal"])
  expect(document.querySelector(SIGN_IN)!.closest("[hidden]")).toBeNull()
})

test("opening and closing Problems keeps the tab portal mounted", async () => {
  const store = signedOutStore()
  await mount(store)
  const content = document.querySelector(SIGN_IN)
  await act(async () => {
    await import("#web/intel/surfaces")
    store.getState().setIntelPanel({ kind: "problems", worktree: { node: SELF_NODE, worktree: "w1" } })
  })
  expect(document.querySelector(SIGN_IN) === content).toBe(true)
  expect(document.querySelector('[role="region"][aria-label="Problems"]')).not.toBeNull()
  act(() => store.getState().setIntelPanel(null))
  expect(document.querySelector(SIGN_IN) === content).toBe(true)
})

test("choosing a tab hides the chat without unmounting it", async () => {
  await mount(signedOutStore())
  const chat = document.querySelector(SIGN_IN)

  await act(async () => document.querySelectorAll<HTMLElement>(TAB)[1]!.click())

  expect(document.querySelector(SIGN_IN)).toBe(chat)
  expect(chat!.closest("[hidden]")).not.toBeNull()
})

test("a split shows two panes and moves the content without remounting it", async () => {
  const store = signedOutStore()
  await mount(store)
  const chat = document.querySelector(SIGN_IN)

  await act(async () => store.getState().splitCenterTab(tabId(SECOND), "main", "right"))
  await act(async () => store.getState().moveCenterTab(tabId(FIRST), groupOrder(store.getState().center.root)[1]!, 0))

  const panes = document.querySelectorAll(PANE)
  expect(panes).toHaveLength(2)
  expect(tabNames(panes[0]!)).toEqual(["Home"])
  expect(tabNames(panes[1]!)).toEqual(["Terminal", "Terminal"])
  expect(panes[1]!.getAttribute("aria-label")).toBe("Pane 2")
  expect(document.querySelector(SIGN_IN)).toBe(chat)
  expect(panes[0]!.contains(chat)).toBe(true)
})

test("chats with the same title show their working folders until renamed", async () => {
  const store = signedOutStore()
  const first = { ...emptySession(SESSION, DIR), title: "Review" }
  const second = { ...emptySession(OTHER, "/checkout"), title: first.title }
  store.setState({ sessions: { [SESSION]: first, [OTHER]: second } })
  store.getState().openCenterTab(chatTab(SESSION, SELF_NODE))
  store.getState().openCenterTab(chatTab(OTHER, SELF_NODE))
  await mount(store)
  const label = (id: string) => document.querySelector(`[data-tab-id="${chatTabId(id)}"] ${TAB}`)!.textContent
  expect(label(SESSION)).toContain("project")
  expect(label(OTHER)).toContain("checkout")
  await act(async () => store.setState({ sessions: { [SESSION]: first, [OTHER]: { ...second, title: "Ship" } } }))
  expect(label(SESSION)).not.toContain("project")
})

test("a hidden chat skips incoming frames and catches up when shown", async () => {
  const store = signedOutStore()
  const session = { ...emptySession(SESSION, DIR), readiness: "ready" as const }
  store.setState({ connection: "online", sessions: { [SESSION]: session }, refresh: async () => undefined, refreshTerminals: async () => undefined, reached: () => undefined })
  store.getState().openCenterTab(chatTab(SESSION, SELF_NODE))
  await mount(store)
  const chat = document.querySelector(CHAT)!
  await act(async () => store.getState().focusCenterTab(tabId(FIRST)))
  const running = reduce(session, [{ type: "turn-started", promptId: "prompt" }])
  await act(async () => store.setState({ sessions: { [SESSION]: running } }))
  expect(chat.getAttribute("data-busy")).toBe("false")
  await act(async () => store.getState().focusCenterTab(chatTabId(SESSION)))
  expect(document.querySelector(CHAT)).toBe(chat)
  expect(chat.getAttribute("data-busy")).toBe("true")
})

test("two chats sit side by side, each showing its own session", async () => {
  const store = signedOutStore()
  store.setState({
    connection: "online",
    refreshTerminals: async () => undefined,
    refresh: async () => undefined,
    reached: () => undefined,
    sessions: Object.fromEntries([SESSION, OTHER].map((id) => [id, { ...emptySession(id, DIR), readiness: "ready" as const }])),
  })
  store.getState().openCenterTab(chatTab(SESSION, SELF_NODE))
  store.getState().openCenterTab(chatTab(OTHER, SELF_NODE))
  store.getState().splitCenterTab(chatTabId(OTHER), "main", "right")
  store.getState().focusCenterTab(chatTabId(SESSION))
  await mount(store)

  const shownChats = (pane: Element) =>
    [...pane.querySelectorAll(CHAT)].filter((chat) => chat.closest("[hidden]") === null).map((chat) => chat.getAttribute("data-session-id"))
  expect([...document.querySelectorAll(PANE)].map(shownChats)).toEqual([[SESSION], [OTHER]])
})

test("a chat stays as it was while the server is unreachable, and gives way to the sign-in once signed out", async () => {
  const store = signedOutStore()
  store.setState({
    connection: "online",
    info: INFO,
    refreshTerminals: async () => undefined,
    refresh: async () => undefined,
    reached: () => undefined,
    resume: () => undefined,
    followEvents: () => undefined,
    refreshLooked: async () => undefined,
    refreshWebhooks: async () => undefined,
    sessions: { [SESSION]: { ...emptySession(SESSION, DIR), readiness: "ready" as const } },
  })
  store.getState().openCenterTab(chatTab(SESSION, SELF_NODE))
  await mount(store)
  const chat = document.querySelector(CHAT)
  expect(chat).not.toBeNull()

  for (const connection of ["unreachable", "online"] as const) {
    await act(async () => store.setState({ connection }))
    expect(document.querySelector(CHAT)).toBe(chat)
    expect(document.querySelector(SIGN_IN)).toBeNull()
    expect(document.querySelector(SERVER_SUMMARY)).toBeNull()
  }

  await act(async () => store.setState({ connection: "signed-out", info: null }))
  expect(document.querySelector(CHAT)).toBeNull()
  expect(document.querySelector(SIGN_IN)).not.toBeNull()
})

test.each<["right" | "bottom" | "left" | "top", number]>([
  ["right", 1],
  ["bottom", 0],
  ["left", 1],
  ["top", 0],
])("a split to the %s keeps the right panel's button in the top right pane only", async (edge, corner) => {
  const store = signedOutStore()
  await mount(store)
  expect(document.querySelectorAll(PANEL_TOGGLE)).toHaveLength(1)

  await act(async () => store.getState().splitCenterTab(tabId(SECOND), "main", edge))

  const panes = [...document.querySelectorAll(PANE)]
  expect(panes.map((pane) => pane.querySelector(PANEL_TOGGLE) !== null)).toEqual([corner === 0, corner === 1])
})

test("a narrow screen has no button for the right panel", async () => {
  await mount(signedOutStore(), true)

  expect(document.querySelector(PANEL_TOGGLE)).toBeNull()
})

test.each([
  ["ArrowRight", 1],
  ["ArrowLeft", 2],
  ["End", 2],
  ["Home", 0],
])("%s moves the keyboard between tabs without choosing one", async (key, focused) => {
  await mount(signedOutStore())
  const tabs = [...document.querySelectorAll<HTMLElement>(TAB)]
  expect(tabs.map((tab) => tab.tabIndex)).toEqual([0, -1, -1])
  tabs[0]!.focus()

  await act(async () => tabs[0]!.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true })))

  expect(document.activeElement).toBe(tabs[focused]!)
  expect(tabs[0]!.getAttribute("aria-selected")).toBe("true")
})

test("the chat tab counts the attachments waiting in the open chat while another tab shows", async () => {
  const store = signedOutStore()
  const attachments = ["#save", "#cancel"].map((label) => contextAttachment({ label, text: label }))
  store.getState().setDraft(SESSION, { text: "", attachments })
  store.getState().openCenterTab(chatTab(SESSION, SELF_NODE))
  store.getState().focusCenterTab(chatTabId(SESSION))
  await mount(store)
  const chat = () => document.querySelector<HTMLElement>(`[data-tab-id="${chatTabId(SESSION)}"] ${TAB}`)!
  expect(chat().getAttribute("aria-label")).toBeNull()

  await act(async () => store.getState().focusCenterTab(tabId(FIRST)))
  expect(chat().getAttribute("aria-label")).toBe(`${sessionTitle({ title: null })}, ${attachmentsWaiting(attachments.length)}`)

  await act(async () => chat().click())
  expect(chat().getAttribute("aria-label")).toBeNull()
})

test("a chat tab names its whole title and directory in its tooltip, and its session's rename dialog opens once the store names it", async () => {
  const store = signedOutStore()
  store.setState({
    connection: "online",
    refreshTerminals: async () => undefined,
    refresh: async () => undefined,
    reached: () => undefined,
    sessions: { [SESSION]: { ...emptySession(SESSION, DIR), title: LONG_TITLE, readiness: "ready" as const } },
  })
  store.getState().openCenterTab(chatTab(SESSION, SELF_NODE))
  store.getState().focusCenterTab(chatTabId(SESSION))
  await mount(store)
  const tab = document.querySelector<HTMLElement>(`[data-tab-id="${chatTabId(SESSION)}"] ${TAB}`)!
  expect(tab.title).toBe(`${LONG_TITLE}\n${DIR}`)
  expect(document.querySelector(TITLE_INPUT)).toBeNull()

  await act(async () => store.getState().focusCenterTab(tabId(FIRST)))
  await act(async () => {
    await import("#web/sessions/rename-form")
    store.getState().setRenaming(SESSION)
  })

  expect(document.querySelector<HTMLInputElement>(TITLE_INPUT)!.value).toBe(LONG_TITLE)
})

test("pinned tabs lead the bar, and their pin button unpins them", async () => {
  const store = signedOutStore()
  store.getState().pinCenterTab(tabId(SECOND))
  await mount(store)

  const pinned = () => document.querySelector(PINNED)!
  expect(tabNames(pinned())).toEqual(["Home", "Terminal"])
  expect([...pinned().querySelectorAll(TAB)].map((tab) => tab.getAttribute("data-pinned"))).toEqual(["true", "true"])
  expect(document.querySelectorAll(UNPIN)).toHaveLength(1)
  expect(document.querySelectorAll('[data-testid="close-terminal"]')).toHaveLength(1)

  await act(async () => document.querySelector<HTMLElement>(UNPIN)!.click())

  expect(tabNames(pinned())).toEqual(["Home"])
  expect(store.getState().center.groups.main).toMatchObject({ tabs: [HOME_TAB, tabId(SECOND), tabId(FIRST)], pinned: 1 })
})

test("starting a tab drag cancels a pending long press and blocks context menus until dragend", async () => {
  const container = await mount(signedOutStore())
  const tab = container.querySelector<HTMLElement>(`${TAB}[aria-selected="true"]`)!
  jest.useFakeTimers()
  tab.focus()
  act(() => void tab.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, pointerType: "touch" })))
  const start = Object.assign(new Event("dragstart", { bubbles: true }), { dataTransfer: new DataTransfer() })
  act(() => void tab.dispatchEvent(start))
  try {
    await act(async () => jest.advanceTimersByTime(LONG_PRESS_MS))
    expect(document.querySelectorAll(TAB_MENU)).toHaveLength(0)
    const menu = new MouseEvent("contextmenu", { bubbles: true, cancelable: true })
    await act(async () => void tab.dispatchEvent(menu))
    expect(menu.defaultPrevented).toBe(true)
    expect(document.querySelectorAll(TAB_MENU)).toHaveLength(0)
    expect(document.activeElement === tab).toBe(true)
  } finally {
    act(() => void tab.dispatchEvent(new DragEvent("dragend", { bubbles: true })))
  }
  await act(async () => void tab.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, button: 2 })))
  expect(document.querySelector(TAB_MENU)).not.toBeNull()
})

test("a stationary touch still opens the tab menu", async () => {
  const container = await mount(signedOutStore(), true)
  const tab = container.querySelector(`${TAB}[aria-selected="true"]`)!
  jest.useFakeTimers()
  act(() => void tab.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, pointerType: "touch" })))
  await act(async () => jest.advanceTimersByTime(LONG_PRESS_MS))
  expect(document.querySelector(TAB_MENU)).not.toBeNull()
})

test("Home has no close or unpin button, and does not drag", async () => {
  await mount(signedOutStore())
  const home = document.querySelector(`[data-tab-id="${HOME_TAB}"]`)!

  expect(home.querySelectorAll("button")).toHaveLength(1)
  expect(home.querySelector(TAB)!.getAttribute("draggable")).toBe("false")
})

test.each([
  ["closes an unpinned tab", false, 1],
  ["leaves a pinned tab open", true, 0],
])("a middle click %s", async (_, pin, closed) => {
  const store = signedOutStore()
  const closeTerminal = mock(async () => null)
  store.setState({ closeTerminal })
  if (pin) store.getState().pinCenterTab(tabId(SECOND))
  await mount(store)
  const tab = document.querySelector<HTMLElement>(`[data-tab-id="${tabId(SECOND)}"] ${TAB}`)!

  await act(async () => tab.dispatchEvent(new MouseEvent("auxclick", { button: MIDDLE, bubbles: true })))

  expect(closeTerminal).toHaveBeenCalledTimes(closed)
})

const switcher = () => document.querySelector<HTMLElement>(`[data-testid="${TAB_SWITCHER}"]`)!
const allTabs = () => document.querySelector<HTMLElement>(`[role="tablist"][aria-label="${ALL_TABS}"]`)

test("a narrow screen's bar shows the shown tab, and its count opens every pane's tabs, pinned first", async () => {
  const store = signedOutStore()
  store.getState().pinCenterTab(tabId(SECOND))
  store.getState().splitCenterTab(tabId(FIRST), "main", "bottom")
  store.getState().focusCenterTab(tabId(FIRST))
  await mount(store, true)

  const pane = document.querySelector(PANE)!
  expect(document.querySelectorAll(PANE)).toHaveLength(1)
  expect([...pane.querySelectorAll(TAB)].map((tab) => tab.closest("[data-tab-id]")!.getAttribute("data-tab-id"))).toEqual([HOME_TAB, tabId(FIRST)])
  expect(pane.querySelector(`[aria-label="${TAB_ACTIONS}"], [aria-label="${NEW_TAB}"]`)).toBeNull()
  expect(switcher().getAttribute("aria-label")).toBe(`${ALL_TABS}, 3`)
  expect(allTabs()).toBeNull()

  await act(async () => switcher().click())

  const rows = [...allTabs()!.querySelectorAll<HTMLElement>(TAB)]
  expect(rows.map((row) => row.closest("[data-tab-id]")!.getAttribute("data-tab-id"))).toEqual([HOME_TAB, tabId(SECOND), tabId(FIRST)])
  expect(rows[0]!.textContent).toBe("Home")
  expect(rows.map((row) => row.getAttribute("aria-selected"))).toEqual(["false", "false", "true"])
  expect(document.querySelector(`[role="dialog"] button[aria-haspopup="menu"]`)!.textContent).toBe(NEW_TAB)

  await act(async () => rows[1]!.click())

  expect(activeTab(store.getState().center)).toBe(tabId(SECOND))
  expect(allTabs()).toBeNull()
})

test.each([
  ["ArrowDown", 1],
  ["ArrowUp", 2],
])("%s moves the keyboard down the list of every tab", async (key, focused) => {
  await mount(signedOutStore(), true)
  await act(async () => switcher().click())
  const rows = [...allTabs()!.querySelectorAll<HTMLElement>(TAB)]
  rows[0]!.focus()

  await act(async () => rows[0]!.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true })))

  expect(document.activeElement).toBe(rows[focused]!)
})

test("news of a watched project's browser leaves the center area undrawn", async () => {
  const store = signedOutStore()
  const page = (title: string) => ({ id: "t1", url: "https://example.com/", title, owner: "user", loading: false }) as Tab
  const news = (title: string) => ({ node: SELF_NODE, project: DIR, running: true, tabs: [page(title)], install: { state: "idle" } }) as BrowserNews
  store.getState().openCenterTab({ kind: "browser", node: SELF_NODE, project: DIR, page: "t1" })
  store.getState().hearBrowser(news("Example"))
  const container = await mount(store)
  const before = drawnWith(container, CenterArea)

  await act(async () => store.getState().hearBrowser(news("Retitled")))

  expect(drawnWith(container, CenterArea)).toBe(before)
})

function incognitoStore() {
  const store = signedOutStore()
  store.setState({ connection: "connecting" })
  const id = store.getState().incognito.start({ node: SELF_NODE, cwd: DIR, sends: false })
  store.getState().openCenterTab({ kind: "incognito", id }, { focus: true })
  return { store, tab: tabId({ kind: "incognito", id }) }
}

test("signing out ends every incognito chat and closes its tab", async () => {
  const { store, tab } = incognitoStore()
  await mount(store)

  await act(async () => store.setState({ connection: "signed-out" }))

  expect(store.getState().incognito.getState()).toEqual({})
  expect(store.getState().center.tabs[tab]).toBeUndefined()
})

test("closing an incognito tab gives the keyboard to the tab its pane shows next", async () => {
  const { store, tab } = incognitoStore()
  await mount(store)

  await act(async () => document.querySelector<HTMLElement>(`[data-tab-id="${tab}"] [aria-label="Close Incognito"]`)!.click())
  await act(async () => await new Promise<void>((resolve) => requestAnimationFrame(() => resolve())))

  expect(store.getState().center.tabs[tab]).toBeUndefined()
  expect(document.activeElement === document.querySelector(`[data-tab-id="${activeTab(store.getState().center)}"] ${TAB}`)).toBe(true)
})

const fileTabId = (path: string) => tabId({ kind: "file", path, ...WORKTREE })

/** Drags `entries` over the only pane at `point`, above `under`, and drops them where the pane accepts them. */
async function dropOnPane(entries: DraggedFiles["entries"], point: { clientX: number; clientY: number }, under: Element[] = []) {
  document.elementsFromPoint = () => under
  const types: string[] = []
  const dataTransfer = { types, dropEffect: "none", effectAllowed: "none", setData: (type: string) => void types.push(type), setDragImage: () => undefined }
  await act(async () => startFilesDrag(dataTransfer as unknown as DataTransfer, { worktree: WORKTREE, root: DIR, entries }))
  const target = document.querySelector<HTMLElement>(PANE_DROP)!
  target.getBoundingClientRect = () => new DOMRect(0, 0, PANE_SIZE, PANE_SIZE)
  const fire = async (type: string) => {
    const event = Object.assign(new MouseEvent(type, { bubbles: true, cancelable: true, ...point }), { dataTransfer })
    await act(async () => void target.dispatchEvent(event))
    return event.defaultPrevented
  }
  const accepted = await fire("dragover")
  const overlay = document.querySelector(DROP_OVERLAY)?.textContent
  if (accepted) await fire("drop")
  return { accepted, overlay }
}

test("files dropped in the middle of a pane open there as kept tabs, without their folders", async () => {
  const store = signedOutStore()
  await mount(store)

  await dropOnPane([{ path: "src", kind: "directory" }, { path: "a.ts", kind: "file" }, { path: "b.ts", kind: "file" }], PANE_CENTER)

  expect(store.getState().center.groups.main!.tabs).toEqual([HOME_TAB, fileTabId("a.ts"), fileTabId("b.ts"), tabId(SECOND), tabId(FIRST)])
  expect(store.getState().center.groups.main!.preview ?? null).toBeNull()
})

test("files dropped on a pane's edge open in a new pane there", async () => {
  const store = signedOutStore()
  await mount(store)

  await dropOnPane([{ path: "a.ts", kind: "file" }, { path: "b.ts", kind: "file" }], PANE_RIGHT)

  const { center } = store.getState()
  const [left, right] = groupOrder(center.root)
  expect(center.groups[left!]!.tabs).toEqual([HOME_TAB, tabId(SECOND), tabId(FIRST)])
  expect(center.groups[right!]!.tabs).toEqual([fileTabId("a.ts"), fileTabId("b.ts")])
})

test("a pane refuses folders alone", async () => {
  await mount(signedOutStore())

  expect((await dropOnPane([{ path: "src", kind: "directory" }], PANE_CENTER)).accepted).toBe(false)
})

test("files and folders dropped on the message box are mentioned in its chat, not opened", async () => {
  const store = signedOutStore()
  store.setState({
    connection: "online",
    refreshTerminals: async () => undefined,
    refresh: async () => undefined,
    reached: () => undefined,
    sessions: { [SESSION]: { ...emptySession(SESSION, DIR), readiness: "ready" as const } },
  })
  store.getState().openCenterTab(chatTab(SESSION, SELF_NODE))
  store.getState().focusCenterTab(chatTabId(SESSION))
  await mount(store)
  const tabs = store.getState().center.groups.main!.tabs
  const box = document.querySelector(`[data-mention-target="${SESSION}"]`)!

  const dropped = await dropOnPane([{ path: "src", kind: "directory" }, { path: "a.ts", kind: "file" }], PANE_CENTER, [box.firstElementChild!])

  expect(dropped).toEqual({ accepted: true, overlay: MENTION_DROP })
  expect(store.getState().drafts[SESSION]!.attachments).toHaveLength(2)
  expect(store.getState().center.groups.main!.tabs).toEqual(tabs)
})
