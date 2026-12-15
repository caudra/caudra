import { afterEach, expect, mock, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"
import { toast } from "sonner"

import { EFFECTS_KEY, REDUCED_EFFECTS, setEffects, useAppliedEffects } from "#web/components/effects"
import { MESSAGING } from "#web/messaging/search"
import { APPEARANCE, NOTIFICATIONS, RESTART_SERVER, RESTARTING, SERVER_SETTINGS, SettingsMenu, settingsActions, SETTINGS } from "#web/components/settings-menu"
import type { Shell } from "#web/components/shell"
import { Shortcuts } from "#web/components/shortcuts"
import { setTheme, THEME_KEY, useAppliedTheme } from "#web/components/theme"
import { SidebarProvider } from "#web/components/ui/sidebar"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { appRouter } from "#web/router"
import { CONNECT_INTERFACE } from "@/lib/pair-interface"
import { until } from "#web/test/owner-agent"
import { createAppStore, StoreContext, type AppStore, type ServerInfo, type WebhookListing } from "@/store"
import { RESTART_PATH } from "@/store/shell"

const DEVICES = "Devices"
const PROVIDER_ACCOUNTS = "Provider accounts"
const NODES = "Nodes"
const INTEGRATIONS = "Integrations"
const APPS = "Apps"
const WEBHOOKS = "Webhooks"
const INBOX = "Inbox"
const NO_TOKENS: WebhookListing = { kind: "listed", tokens: [] }
const DARK = "Dark"
const CLOSE = "Close"
const DARK_CLASS = "dark"
const TRIGGER = `[aria-label="${SETTINGS}"]`
const SERVER_VERSION = '[data-testid="server-version"]'
const RELEASE_NOTES = "release-notes"
const RELEASE_SECTION = "v0-2-0-preview-17"
const CONFIRM_RESTART = '[data-testid="confirm-restart-server"]'
const BINARY_FAILS = "Not restarting: /usr/bin/caudra --version failed (exit status: 1)."
const ACCEPTED = 202
const CONFLICT = 409
const INFO: ServerInfo = { version: "0.2.0-preview.17", pid: 42, started_at: "2026-11-11T00:00:00Z", ephemeral: false }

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

async function mount(
  connection: "online" | "unreachable",
  info: ServerInfo | null = null,
  webhookListing: WebhookListing | null = null,
  fetch: (input: RequestInfo | URL, init?: RequestInit) => Promise<Response> = () => new Promise<Response>(() => undefined)
) {
  const store: AppStore = createAppStore({
    fetch,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.setState({ connection, info, webhookListing })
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
  return router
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

/** Opens the settings menu, then its Appearance submenu. */
async function openAppearance() {
  await openMenu()
  await select(menuItem(APPEARANCE))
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

test.each(["online", "unreachable"] as const)(
  "the version opens the Docs panel at its release notes while %s",
  async (connection) => {
    const router = await mount(connection, INFO)
    await openMenu()

    await select(document.querySelector<HTMLElement>(SERVER_VERSION)!)
    await settle()

    const { panel, doc, section } = router.state.location.search
    expect({ panel, doc, section }).toEqual({ panel: "docs", doc: RELEASE_NOTES, section: RELEASE_SECTION })
    expect(document.querySelector('[role="menu"]')).toBeNull()
  }
)

test("picking a theme saves it and shows the page in it", async () => {
  await mount("online")
  await openAppearance()
  expect(menuItem("System").getAttribute("aria-checked")).toBe("true")

  await select(menuItem(DARK))

  expect(localStorage.getItem(THEME_KEY)).toBe("dark")
  expect(document.documentElement.classList.contains(DARK_CLASS)).toBe(true)
  await openAppearance()
  expect(menuItem(DARK).getAttribute("aria-checked")).toBe("true")
})

test("picking effects saves them, and Full keeps blurs and animations on a browser without a GPU", async () => {
  await mount("online")
  await openAppearance()
  expect(menuItem("Auto").getAttribute("aria-checked")).toBe("true")

  await select(menuItem("Reduced"))
  expect(localStorage.getItem(EFFECTS_KEY)).toBe("reduced")
  expect(document.documentElement.hasAttribute(REDUCED_EFFECTS)).toBe(true)

  await openAppearance()
  await select(menuItem("Full"))
  expect(localStorage.getItem(EFFECTS_KEY)).toBe("full")
  expect(document.documentElement.hasAttribute(REDUCED_EFFECTS)).toBe(false)
})

test.each([
  [DEVICES, "/hub/devices"],
  [NODES, "/nodes"],
  [INTEGRATIONS, "/hub/integrations"],
  [APPS, "/hub/apps"],
  [MESSAGING, "/hub/messaging"],
])("%s opens its page at %s", async (title, path) => {
  const router = await mount("online", null, NO_TOKENS)
  await openMenu()

  await select(menuItem(title))
  await settle()

  expect(router.latestLocation.pathname).toBe(path)
  expect(document.querySelector('[role="menu"]')).toBeNull()
})

test.each([PROVIDER_ACCOUNTS, INBOX, WEBHOOKS])("%s opens its dialog, which returns the keyboard to the settings button", async (title) => {
  await mount("online", null, NO_TOKENS)
  await openMenu()

  await select(menuItem(title))
  if (title === PROVIDER_ACCOUNTS) await act(async () => { await import("#web/provider-accounts/panel") })
  await settle()

  const opened = sheet(title)
  expect(opened?.textContent).toContain(title)
  expect(document.querySelector('[role="menu"]')).toBeNull()
  await act(async () => [...opened!.querySelectorAll("button")].find((button) => button.textContent === CLOSE)!.click())
  await settle()
  expect(sheet(title)?.textContent).toBeUndefined()
  expect(document.activeElement).toBe(trigger())
})

test.each([
  ["routes mail", true, NO_TOKENS],
  ["routes no mail", false, { kind: "unavailable" } as const],
  ["has not answered", false, null],
])("a hub that %s offers Webhooks: %p", async (_, offered, listing) => {
  await mount("online", null, listing)
  await openMenu()

  expect(document.querySelector('[data-testid="open-webhooks"]') !== null).toBe(offered)
})

test("the menu leads with where to go, then Appearance, which names the current theme", async () => {
  await mount("online", null, NO_TOKENS)
  await openMenu()

  const items = [...document.querySelectorAll<HTMLElement>('[role="menu"] > [role="menuitem"]')].map((item) => item.textContent)
  expect(items.slice(0, 12)).toEqual([DEVICES, `${INBOX}…`, MESSAGING, NODES, SERVER_SETTINGS, INTEGRATIONS, APPS, CONNECT_INTERFACE, NOTIFICATIONS, `${PROVIDER_ACCOUNTS}…`, `${WEBHOOKS}…`, `${APPEARANCE}System`])
  expect(document.querySelector('[role="menuitemradio"]')).toBeNull()
})

test("a server out of reach greys out Devices, Nodes and Restart server, in the menu and the palette", async () => {
  await mount("unreachable")
  await openMenu()

  expect([DEVICES, NODES, SERVER_SETTINGS, INTEGRATIONS, APPS, CONNECT_INTERFACE, NOTIFICATIONS, INBOX, MESSAGING, RESTART_SERVER].map((name) => menuItem(name).hasAttribute("data-disabled"))).toEqual([true, true, true, true, true, true, true, true, true, true])
  expect(menuItem("Keyboard shortcuts").hasAttribute("data-disabled")).toBe(false)
})

test("the palette opens Devices, Nodes and Restart server only while the server answers, and sets the theme and effects", () => {
  const shell: Shell = { openPalette: mock(), newSession: mock(), openHelp: mock(), openDevices: mock(), openProviderAccounts: mock(), openNodes: mock(), openSettings: mock(), openIntegrations: mock(), openApps: mock(), openConnect: mock(), openPush: mock(), openMessaging: mock(), openWebhooks: mock(), openInbox: mock(), openIssues: mock(), askRestart: mock() }
  const labels = (online: boolean, webhooks = false) => settingsActions(shell, online, webhooks).map((action) => action.label)
  const page = ["Theme: Light", "Theme: Dark", "Theme: System", "Effects: Auto", "Effects: Full", "Effects: Reduced"]
  const run = (label: string) => settingsActions(shell, false, false).find((action) => action.label === label)!.run()

  expect(labels(true)).toEqual(["Open Devices", "Open Provider accounts", "Open Nodes", `Open ${SERVER_SETTINGS}`, "Open Integrations", "Open Apps", `Open ${CONNECT_INTERFACE}`, `Open ${NOTIFICATIONS}`, "Open Inbox", `Open ${MESSAGING}`, RESTART_SERVER, ...page])
  expect(labels(true, true)).toEqual(["Open Devices", "Open Provider accounts", "Open Nodes", `Open ${SERVER_SETTINGS}`, "Open Integrations", "Open Apps", `Open ${CONNECT_INTERFACE}`, `Open ${NOTIFICATIONS}`, "Open Inbox", `Open ${MESSAGING}`, "Open Webhooks", RESTART_SERVER, ...page])
  expect(labels(false, true)).toEqual(page)
  settingsActions(shell, true, false).find((action) => action.label === "Open Nodes")!.run()
  settingsActions(shell, true, false).find((action) => action.label === `Open ${SERVER_SETTINGS}`)!.run()
  expect(shell.openSettings).toHaveBeenCalledTimes(1)
  expect(shell.openNodes).toHaveBeenCalledTimes(1)
  settingsActions(shell, true, false).find((action) => action.label === RESTART_SERVER)!.run()
  expect(shell.askRestart).toHaveBeenCalledTimes(1)
  run("Theme: Dark")
  expect(localStorage.getItem(THEME_KEY)).toBe("dark")
  run("Effects: Reduced")
  expect(localStorage.getItem(EFFECTS_KEY)).toBe("reduced")
})

test.each([
  [ACCEPTED, "", RESTARTING],
  [CONFLICT, BINARY_FAILS, BINARY_FAILS],
])("Restart server asks first, then asks the server to restart, which answers %p", async (status, body, shown) => {
  const restarts: (string | undefined)[] = []
  const fetch = (input: RequestInfo | URL, init?: RequestInit) => {
    if (String(input) !== RESTART_PATH) return new Promise<Response>(() => undefined)
    restarts.push(init?.method)
    return Promise.resolve(new Response(body || null, { status }))
  }
  await mount("online", null, null, fetch)
  await openMenu()

  await select(menuItem(RESTART_SERVER))
  await settle()
  expect(restarts).toEqual([])
  const start = toast.getHistory().length
  await act(async () => document.querySelector<HTMLElement>(CONFIRM_RESTART)!.click())
  await until(() => toast.getHistory().length > start)

  expect(restarts).toEqual(["POST"])
  expect(toast.getHistory().slice(start).map((entry) => "title" in entry && entry.title)).toEqual([shown])
})
