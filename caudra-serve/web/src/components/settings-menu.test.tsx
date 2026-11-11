import { afterEach, expect, mock, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { EFFECTS_KEY, REDUCED_EFFECTS, setEffects, useAppliedEffects } from "@/components/effects"
import { SettingsMenu, settingsActions, SETTINGS } from "@/components/settings-menu"
import type { Shell } from "@/components/shell"
import { Shortcuts } from "@/components/shortcuts"
import { setTheme, THEME_KEY, useAppliedTheme } from "@/components/theme"
import { SidebarProvider } from "@/components/ui/sidebar"
import { TooltipProvider } from "@/components/ui/tooltip"
import { appRouter } from "@/router"
import { createAppStore, StoreContext, type AppStore } from "@/store"

const DEVICES = "Devices"
const NODES = "Nodes"
const INTEGRATIONS = "Integrations"
const DARK = "Dark"
const CLOSE = "Close"
const DARK_CLASS = "dark"
const TRIGGER = `[aria-label="${SETTINGS}"]`
const SERVER_VERSION = '[data-testid="server-version"]'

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
  act(() => setTheme("system"))
  localStorage.removeItem(THEME_KEY)
  document.documentElement.classList.remove(DARK_CLASS)
  act(() => setEffects("auto"))
  localStorage.removeItem(EFFECTS_KEY)
  document.documentElement.removeAttribute(REDUCED_EFFECTS)
})

function Page() {
  useAppliedTheme()
  useAppliedEffects()
  return (
    <Shortcuts>
      <SettingsMenu />
    </Shortcuts>
  )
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
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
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
            <SidebarProvider>
              <Page />
            </SidebarProvider>
          </TooltipProvider>
        </StoreContext.Provider>
      </RouterContextProvider>
    )
  )
}

const trigger = () => document.querySelector<HTMLElement>(TRIGGER)!

async function openMenu() {
  await act(async () => {
    trigger().focus()
    trigger().dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0 }))
  })
}

const menuItem = (name: string) =>
  [...document.querySelectorAll<HTMLElement>('[role="menuitemradio"], [role="menuitem"]')].find((item) =>
    item.textContent!.startsWith(name)
  )!

async function select(item: HTMLElement) {
  await act(async () => {
    item.focus()
    item.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, key: "Enter" }))
  })
}

const sheet = (title: string) =>
  [...document.querySelectorAll<HTMLElement>('[role="dialog"]')].find(
    (dialog) => dialog.querySelector("h2")?.textContent === title
  )

/** Lets a closed dialog hand the keyboard back, which Radix does on a timer. */
const settle = () => act(() => new Promise<void>((resolve) => setTimeout(resolve, 0)))

test("the server's version shows in the menu, not on the button", async () => {
  await mount("online")
  expect(document.querySelector(SERVER_VERSION)).toBeNull()

  await openMenu()

  expect(document.querySelector(`[role="menu"] ${SERVER_VERSION}`)).not.toBeNull()
})

test("picking a theme saves it and shows the page in it", async () => {
  await mount("online")
  await openMenu()
  expect(menuItem("System").getAttribute("aria-checked")).toBe("true")

  await select(menuItem(DARK))

  expect(localStorage.getItem(THEME_KEY)).toBe("dark")
  expect(document.documentElement.classList.contains(DARK_CLASS)).toBe(true)
  await openMenu()
  expect(menuItem(DARK).getAttribute("aria-checked")).toBe("true")
})

test("picking effects saves them, and Full keeps blurs and animations on a browser without a GPU", async () => {
  await mount("online")
  await openMenu()
  expect(menuItem("Auto").getAttribute("aria-checked")).toBe("true")

  await select(menuItem("Reduced"))
  expect(localStorage.getItem(EFFECTS_KEY)).toBe("reduced")
  expect(document.documentElement.hasAttribute(REDUCED_EFFECTS)).toBe(true)

  await openMenu()
  await select(menuItem("Full"))
  expect(localStorage.getItem(EFFECTS_KEY)).toBe("full")
  expect(document.documentElement.hasAttribute(REDUCED_EFFECTS)).toBe(false)
})

test.each([DEVICES, NODES, INTEGRATIONS])("%s opens its dialog, which returns the keyboard to the settings button", async (title) => {
  await mount("online")
  await openMenu()

  await select(menuItem(title))
  if (title === INTEGRATIONS) await act(async () => { await import("@/integrations/settings-dialog") })
  await settle()

  const opened = sheet(title)
  expect(opened?.textContent).toContain(title)
  expect(document.querySelector('[role="menu"]')).toBeNull()
  await act(async () => [...opened!.querySelectorAll("button")].find((button) => button.textContent === CLOSE)!.click())
  await settle()
  expect(sheet(title)?.textContent).toBeUndefined()
  expect(document.activeElement).toBe(trigger())
})

test("a server out of reach greys out Devices and Nodes, in the menu and the palette", async () => {
  await mount("unreachable")
  await openMenu()

  expect([DEVICES, NODES, INTEGRATIONS].map((name) => menuItem(name).hasAttribute("data-disabled"))).toEqual([true, true, true])
  expect(menuItem("Keyboard shortcuts").hasAttribute("data-disabled")).toBe(false)
})

test("the palette opens Devices and Nodes only while the server answers, and sets the theme and effects", () => {
  const shell: Shell = { openPalette: mock(), newSession: mock(), openHelp: mock(), openDevices: mock(), openNodes: mock(), openIntegrations: mock(), openIssues: mock() }
  const labels = (online: boolean) => settingsActions(shell, online).map((action) => action.label)
  const page = ["Theme: Light", "Theme: Dark", "Theme: System", "Effects: Auto", "Effects: Full", "Effects: Reduced"]
  const run = (label: string) => settingsActions(shell, false).find((action) => action.label === label)!.run()

  expect(labels(true)).toEqual(["Open Devices", "Open Nodes", "Open Integrations", ...page])
  expect(labels(false)).toEqual(page)
  settingsActions(shell, true).find((action) => action.label === "Open Nodes")!.run()
  expect(shell.openNodes).toHaveBeenCalledTimes(1)
  run("Theme: Dark")
  expect(localStorage.getItem(THEME_KEY)).toBe("dark")
  run("Effects: Reduced")
  expect(localStorage.getItem(EFFECTS_KEY)).toBe("reduced")
})
