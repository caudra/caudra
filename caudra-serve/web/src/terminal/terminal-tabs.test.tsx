import { afterEach, describe, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { createAppStore, StoreContext, type AppStore } from "@/store"
import { TERMINALS_PATH, type TerminalInfo } from "@/terminal/api"
import { CHAT_TAB, EXITED, MainTabs, NO_DIRECTORY } from "@/terminal/terminal-tabs"

const DIR = "/work/app"
const RUNNING = 1
const FINISHED = 2
const CHAT_TEXT = "the chat"
const TERMINAL_TAB = '[data-testid="terminal-tab"]'
const TERMINAL_SCREEN = '[data-testid="terminal-screen"]'
const NEW_TERMINAL = '[data-testid="new-terminal"]'
const CHAT_TAB_BUTTON = '[data-testid="chat-tab"]'

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) {
    act(() => root.unmount())
  }
  document.body.replaceChildren()
})

const terminal = (id: number, exited = false): TerminalInfo => ({ id, cwd: DIR, command: null, exited })

function serverStore(running: TerminalInfo[]): AppStore {
  return createAppStore({
    fetch: (async (path: string) =>
      path === TERMINALS_PATH ? Response.json(running) : new Response(null)) as typeof globalThis.fetch,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    openTerminalSocket: () => ({ send: () => undefined, close: () => undefined }),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
}

const settle = () => act(() => new Promise<void>((resolve) => setTimeout(resolve, 0)))

async function mountTabs(store: AppStore): Promise<HTMLElement> {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() =>
    root.render(
      <StoreContext.Provider value={store}>
        <MainTabs chat={<p>{CHAT_TEXT}</p>} />
      </StoreContext.Provider>
    )
  )
  await settle()
  return container
}

test("the tabs name each running terminal, mark one that exited, and say where a new one cannot start", async () => {
  const page = await mountTabs(serverStore([terminal(RUNNING), terminal(FINISHED, true)]))

  const tabs = [...page.querySelectorAll(TERMINAL_TAB)]
  expect(tabs.map((tab) => tab.getAttribute("data-exited"))).toEqual(["false", "true"])
  expect(tabs[1].textContent).toContain(EXITED)
  const create = page.querySelector<HTMLButtonElement>(NEW_TERMINAL)
  expect(create?.disabled).toBe(true)
  expect(create?.title).toBe(NO_DIRECTORY)
})

test("every terminal stays mounted while another tab shows", async () => {
  const store = serverStore([terminal(RUNNING), terminal(FINISHED)])
  const page = await mountTabs(store)

  act(() => store.getState().showTerminal(FINISHED))
  const whileTerminal = page.querySelectorAll(TERMINAL_SCREEN).length
  act(() => store.getState().showChat())

  expect([whileTerminal, page.querySelectorAll(TERMINAL_SCREEN).length]).toEqual([2, 2])
  expect(page.textContent).toContain(CHAT_TEXT)
})

test("picking a terminal's tab shows it, and the chat tab shows the chat again", async () => {
  const store = serverStore([terminal(RUNNING)])
  const page = await mountTabs(store)
  const press = (element: Element | null) =>
    act(() => {
      element?.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0 }))
      element?.dispatchEvent(new MouseEvent("click", { bubbles: true, button: 0 }))
    })

  press(page.querySelector(TERMINAL_TAB))
  const shownTerminal = store.getState().view
  press(page.querySelector(CHAT_TAB_BUTTON))

  expect([shownTerminal, store.getState().view]).toEqual([{ kind: "terminal", id: RUNNING }, { kind: CHAT_TAB }])
})

test("the arrow keys move between tabs without switching, and Enter shows the tab", async () => {
  const store = serverStore([terminal(RUNNING)])
  const page = await mountTabs(store)
  const chat = page.querySelector<HTMLElement>(CHAT_TAB_BUTTON)!
  const tab = page.querySelector<HTMLElement>(TERMINAL_TAB)!
  const key = (element: HTMLElement, name: string) =>
    act(() => {
      element.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, key: name }))
    })

  act(() => chat.focus())
  key(chat, "ArrowRight")
  await settle()
  const arrived = document.activeElement === tab
  const whileOnTab = store.getState().view
  key(tab, "Enter")

  expect(arrived).toBe(true)
  expect([whileOnTab, store.getState().view]).toEqual([{ kind: CHAT_TAB }, { kind: "terminal", id: RUNNING }])
})

const nextFrame = () => act(() => new Promise<void>((resolve) => requestAnimationFrame(() => resolve())))

function holdsKeyboard(page: HTMLElement): boolean[] {
  return [...page.querySelectorAll(TERMINAL_SCREEN)].map((screen) => screen.contains(document.activeElement))
}

test("a click on a terminal's tab hands that terminal the keyboard once the tab took focus", async () => {
  const page = await mountTabs(serverStore([terminal(RUNNING), terminal(FINISHED)]))
  const tab = page.querySelectorAll<HTMLElement>(TERMINAL_TAB)[1]!

  act(() => {
    tab.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0 }))
    tab.focus()
  })
  const onTab = document.activeElement === tab
  await nextFrame()

  expect(onTab).toBe(true)
  expect(holdsKeyboard(page)).toEqual([false, true])
})

test("a terminal shown without its tab, as one just opened, takes the keyboard", async () => {
  const store = serverStore([terminal(RUNNING), terminal(FINISHED)])
  const page = await mountTabs(store)

  act(() => store.getState().showTerminal(RUNNING))
  await nextFrame()

  expect(holdsKeyboard(page)).toEqual([true, false])
})

const PAGE_BACK: [string, () => void][] = [
  ["the window regains focus", () => window.dispatchEvent(new Event("focus"))],
  ["the tab shows again", () => document.dispatchEvent(new Event("visibilitychange"))],
]

const ELSEWHERE: [string, () => void, boolean][] = [
  ["nothing had focus, the terminal takes the keyboard back", () => undefined, true],
  ["a button had focus, the terminal takes the keyboard back", () => focusNew("button"), true],
  ["the reader types in a field, the field keeps the keyboard", () => focusNew("input"), false],
  ["the reader types in a text area, the text area keeps the keyboard", () => focusNew("textarea"), false],
  ["a dialog is open, the terminal leaves the keyboard alone", openDialog, false],
]

function focusNew(tag: "button" | "input" | "textarea") {
  const element = document.createElement(tag)
  document.body.append(element)
  element.focus()
}

function openDialog() {
  const dialog = document.createElement("div")
  dialog.setAttribute("role", "dialog")
  document.body.append(dialog)
}

describe.each(PAGE_BACK)("when %s", (_, back) => {
  test.each(ELSEWHERE)("and %s", async (_, elsewhere, refocused) => {
    const store = serverStore([terminal(RUNNING)])
    const page = await mountTabs(store)
    act(() => store.getState().showTerminal(RUNNING))
    await nextFrame()
    ;(document.activeElement as HTMLElement).blur()
    elsewhere()

    act(back)

    expect(holdsKeyboard(page)).toEqual([refocused])
  })

  test("a terminal behind the chat leaves the keyboard alone", async () => {
    const store = serverStore([terminal(RUNNING)])
    const page = await mountTabs(store)
    act(() => store.getState().showTerminal(RUNNING))
    await nextFrame()
    act(() => store.getState().showChat())
    ;(document.activeElement as HTMLElement).blur()

    act(back)

    expect(holdsKeyboard(page)).toEqual([false])
  })
})
