import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { AppMenu, NEW_SESSION, SEARCH_EVERYTHING, ShellContext, type Shell } from "#web/components/shell"
import { EXIT_FULL_SCREEN, FULL_SCREEN } from "#web/hooks/use-fullscreen"
import { APP_MENU } from "#web/lib/menu-labels"
import { createAppStore, StoreContext, type AppStore } from "@/store"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

const STUBBED = ["fullscreenEnabled", "fullscreenElement", "exitFullscreen"] as const

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  for (const key of STUBBED) delete (document as unknown as Record<string, unknown>)[key]
  delete (document.documentElement as Partial<HTMLElement>).requestFullscreen
})

/** A browser whose Fullscreen API is `enabled`, and whose requests change `fullscreenElement` as one does. */
function stubFullscreen(enabled: boolean) {
  let element: Element | null = null
  const change = (next: Element | null) => {
    element = next
    document.dispatchEvent(new Event("fullscreenchange"))
    return Promise.resolve()
  }
  Object.defineProperty(document, "fullscreenEnabled", { configurable: true, get: () => enabled })
  Object.defineProperty(document, "fullscreenElement", { configurable: true, get: () => element })
  Object.defineProperty(document, "exitFullscreen", { configurable: true, value: () => change(null) })
  document.documentElement.requestFullscreen = () => change(document.documentElement)
}

async function mount(connection: "online" | "unreachable") {
  const store: AppStore = createAppStore({
    fetch: () => new Promise<Response>(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.setState({ connection })
  const shell = { openPalette: mock(), newSession: mock() } as unknown as Shell
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () =>
    root.render(
      <StoreContext.Provider value={store}>
        <ShellContext.Provider value={shell}>
          <AppMenu />
        </ShellContext.Provider>
      </StoreContext.Provider>
    )
  )
  const trigger = document.querySelector<HTMLElement>(`[aria-label="${APP_MENU}"]`)!
  await act(async () => {
    trigger.focus()
    trigger.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0 }))
  })
  return shell
}

const menuItem = (name: string) => [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((item) => item.textContent === name)!

async function select(name: string) {
  await act(async () => {
    menuItem(name).focus()
    menuItem(name).dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, key: "Enter" }))
  })
}

test("the phone's menu searches everything and starts a session", async () => {
  const shell = await mount("online")
  await select(SEARCH_EVERYTHING)
  expect(shell.openPalette).toHaveBeenCalledTimes(1)

  const again = document.querySelector<HTMLElement>(`[aria-label="${APP_MENU}"]`)!
  await act(async () => again.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0 })))
  await select(NEW_SESSION)
  expect(shell.newSession).toHaveBeenCalledTimes(1)
})

test("the phone's menu waits for the server before it searches or starts a session", async () => {
  await mount("unreachable")
  for (const name of [SEARCH_EVERYTHING, NEW_SESSION]) expect(menuItem(name).getAttribute("aria-disabled")).toBe("true")
})

test("a browser without full screen leaves it out of the menu", async () => {
  stubFullscreen(false)
  await mount("online")
  expect(menuItem(FULL_SCREEN)).toBeUndefined()
})

test("full screen fills the screen, then the item offers to leave it", async () => {
  stubFullscreen(true)
  await mount("online")

  await select(FULL_SCREEN)
  expect(document.fullscreenElement).toBe(document.documentElement)

  const trigger = document.querySelector<HTMLElement>(`[aria-label="${APP_MENU}"]`)!
  await act(async () => trigger.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0 })))
  await select(EXIT_FULL_SCREEN)
  expect(document.fullscreenElement).toBeNull()
})
