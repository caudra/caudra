import { afterEach, expect, mock, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { EFFECTS_KEY, REDUCED_EFFECTS, setEffects, useAppliedEffects } from "#web/components/effects"
import { destinations, MIGRATE_TITLE, NOTIFICATIONS, RESTART_SERVER, RESTARTING, SERVER_SETTINGS, SettingsMenu, settingsActions, SETTINGS } from "#web/components/settings-menu"
import type { Shell } from "#web/components/shell"
import { Shortcuts } from "#web/components/shortcuts"
import { setTheme, THEME_KEY, useAppliedTheme } from "#web/components/theme"
import { SidebarProvider } from "#web/components/ui/sidebar"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { appRouter } from "#web/router"
import { MANAGE, PREFERENCES } from "#web/fleet/navigation"
import { OVERVIEW, pageAddress, pageNamed, SPACE_PAGES } from "#web/spaces/space-pages"
import { CONNECT_INTERFACE } from "@/lib/pair-interface"
import { SESSION_HOSTS } from "@/sessions/hosts"
import { SPACES } from "@/spaces/text"
import { CLIENT, ONLY_GENERAL, TEST_SPACES } from "@/test/spaces"
import { until } from "#web/test/owner-agent"
import { toastsFromNow } from "#web/test/toasts"
import { createAppStore, StoreContext, type AppState, type AppStore, type ServerInfo, type WebhookListing } from "@/store"
import { MIGRATING_RESTART_PATH, MIGRATION_REQUIRED, RESTART_PATH } from "@/store/shell"

const DEVICES = "Devices"
const PROVIDER_ACCOUNTS = "Provider accounts"
const NODES = "Nodes"
const INTEGRATIONS = "Integrations"
const AGENTS = pageNamed("agents")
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
const CONFIRM_MIGRATION = '[data-testid="confirm-migrate-restart"]'
const CANCEL = "Cancel"
const BINARY_FAILS = "Not restarting: /usr/bin/caudra --version failed (exit status: 1)."
const HOST_BUSY = "Not restarting: the session host for ~/work/api is busy."
const MIGRATION_REASON = `${MIGRATION_REQUIRED} Save and stop 2 idle session host(s) and reopen them after the upgrade. To confirm, run \`caudra serve restart --migrate\`.`
const MIGRATION_NOT_FIRST = `Not restarting: another caudra process holds the database. ${MIGRATION_REQUIRED}`
const PLAIN_RESTART = `POST ${RESTART_PATH}`
const MIGRATING_RESTART = `POST ${MIGRATING_RESTART_PATH}`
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
  fetch: (input: RequestInfo | URL, init?: RequestInit) => Promise<Response> = () => new Promise<Response>(() => undefined),
  spaces: Partial<Pick<AppState, "spaces" | "space">> = {}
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
  store.setState({ connection, info, webhookListing, ...spaces })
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

async function openPreferences() {
  await openMenu()
  await select(menuItem(PREFERENCES))
  await settle()
}

const choice = (name: string) => [...document.querySelectorAll<HTMLElement>('[role="radio"]')].find((item) => item.textContent === name)!
const click = (button: HTMLElement) => act(async () => button.click())

async function manage(name: string) {
  await select(menuItem(MANAGE))
  await settle()
  await click([...sheet(MANAGE)!.querySelectorAll("button")].find((button) => button.textContent === name)!)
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
  await openPreferences()
  expect(choice("System").getAttribute("aria-checked")).toBe("true")

  await click(choice(DARK))

  expect(localStorage.getItem(THEME_KEY)).toBe("dark")
  expect(document.documentElement.classList.contains(DARK_CLASS)).toBe(true)
  expect(choice(DARK).getAttribute("aria-checked")).toBe("true")
})

test("picking effects saves them, and Full keeps blurs and animations on a browser without a GPU", async () => {
  await mount("online")
  await openPreferences()
  expect(choice("Auto").getAttribute("aria-checked")).toBe("true")

  await click(choice("Reduced"))
  expect(localStorage.getItem(EFFECTS_KEY)).toBe("reduced")
  expect(document.documentElement.hasAttribute(REDUCED_EFFECTS)).toBe(true)

  await click(choice("Full"))
  expect(localStorage.getItem(EFFECTS_KEY)).toBe("full")
  expect(document.documentElement.hasAttribute(REDUCED_EFFECTS)).toBe(false)
})

test.each([
  [DEVICES, "/hub/devices"],
  [NODES, "/nodes"],
  [SPACES, OVERVIEW],
  [INTEGRATIONS, "/hub/integrations"],
  ...SPACE_PAGES.map((page) => [page.label, pageAddress(page, null)]),
])("Manage opens %s at %s", async (title, path) => {
  const router = await mount("online", null, NO_TOKENS)
  await openMenu()

  await manage(title)
  await settle()

  expect(router.latestLocation.pathname).toBe(path)
  expect(document.querySelector('[role="menu"]')).toBeNull()
})

test.each([
  ["the pages of the picked space", TEST_SPACES, CLIENT],
  ["the pages of every space while there is only General", ONLY_GENERAL, null],
])("Manage opens %s", async (_, spaces, shown) => {
  const router = await mount("online", null, null, undefined, { spaces, space: CLIENT })
  await openMenu()

  await manage(AGENTS.label)

  expect(router.latestLocation.pathname).toBe(pageAddress(AGENTS, shown))
})

test("the menu opens the overview of the spaces", async () => {
  const router = await mount("online")
  await openMenu()

  await select(menuItem(SPACES))

  expect(router.latestLocation.pathname).toBe(OVERVIEW)
})

test.each([PROVIDER_ACCOUNTS, INBOX, WEBHOOKS])("%s opens its dialog, which returns the keyboard to the settings button", async (title) => {
  await mount("online", null, NO_TOKENS)
  await openMenu()

  if (title === INBOX) await select(menuItem(title))
  else await manage(title)
  if (title === PROVIDER_ACCOUNTS) await act(async () => { await import("#web/provider-accounts/panel") })
  await settle()

  const opened = sheet(title)
  expect(opened?.textContent).toContain(title)
  expect(document.querySelector('[role="menu"]')).toBeNull()
  await act(async () => [...opened!.querySelectorAll("button")].find((button) => button.textContent === CLOSE)!.click())
  await settle()
  expect(sheet(title)?.textContent).toBeUndefined()
  expect(document.activeElement === trigger()).toBe(true)
})

test.each([
  ["routes mail", true, NO_TOKENS],
  ["routes no mail", false, { kind: "unavailable" } as const],
  ["has not answered", false, null],
])("a hub that %s offers Webhooks: %p", async (_, offered, listing) => {
  await mount("online", null, listing)
  await openMenu()
  await select(menuItem(MANAGE))

  expect(document.querySelector('[data-testid="open-webhooks"]') !== null).toBe(offered)
})

test("the launcher separates workspace destinations, browser preferences and management", async () => {
  await mount("online", null, NO_TOKENS)
  await openMenu()
  const items = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].map((item) => item.textContent)
  expect(items.slice(0, 4)).toEqual([`${INBOX}…`, SPACES, `${PREFERENCES}This browser`, `${MANAGE}Hub & nodes`])
  expect(menuItem(DEVICES)).toBeUndefined()
})

test("Manage finds hub resources by alias and opens the match from the keyboard", async () => {
  const router = await mount("online")
  await openMenu()
  await select(menuItem(MANAGE))
  const input = sheet(MANAGE)!.querySelector("input")!
  const move = (key: string) => document.activeElement!.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, key }))
  input.focus()
  move("ArrowDown")
  const first = document.activeElement
  expect(first?.tagName).toBe("BUTTON")
  move("ArrowDown")
  expect(document.activeElement).not.toBe(first)
  move("ArrowUp")
  move("ArrowUp")
  expect(document.activeElement).toBe(input)
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "hub environment")
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })
  expect(sheet(MANAGE)?.textContent).not.toContain(DEVICES)
  await act(async () => { input.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, key: "Enter" })) })
  expect(router.latestLocation.pathname).toBe("/hub/env")
})

test("offline disables remote actions but preferences still apply locally", async () => {
  await mount("unreachable")
  await openMenu()
  for (const name of [MANAGE, SPACES, INBOX]) expect(menuItem(name).hasAttribute("data-disabled")).toBe(true)
  expect(menuItem("Keyboard shortcuts").hasAttribute("data-disabled")).toBe(false)
  await select(menuItem(PREFERENCES))
  expect(sheet(PREFERENCES)?.textContent).toContain("immediately in this browser")
  expect(document.querySelector<HTMLButtonElement>('[data-testid="open-push"]')!.disabled).toBe(true)
  await click(choice(DARK))
  expect(localStorage.getItem(THEME_KEY)).toBe("dark")
})

test("the palette opens Devices, Nodes, the pages of the spaces and Restart server only while the server answers, and sets the theme and effects", () => {
  const shell: Shell = { openPalette: mock(), newSession: mock(), openHelp: mock(), openDevices: mock(), openProviderAccounts: mock(), openNodes: mock(), openSettings: mock(), openIntegrations: mock(), openConnect: mock(), openPush: mock(), openMessaging: mock(), openBudget: mock(), openWebhooks: mock(), openInbox: mock(), openIssues: mock(), askRestart: mock() }
  const openPage = mock()
  const actions = (online: boolean, webhooks = false, hosts = false) => settingsActions(shell, online, destinations(shell, { webhooks, hosts }, mock(), openPage), mock())
  const labels = (online: boolean, webhooks = false, hosts = false) => actions(online, webhooks, hosts).map((action) => action.label)
  const page = ["Theme: Light", "Theme: Dark", "Theme: System", "Effects: Auto", "Effects: Full", "Effects: Reduced"]
  const run = (label: string) => actions(false).find((action) => action.label === label)!.run()

  expect(labels(true)).toEqual(expect.arrayContaining(["Open Devices", "Open Provider accounts", "Open Nodes", `Open ${SPACES}`, `Open ${SERVER_SETTINGS}`, "Open Integrations", `Open ${CONNECT_INTERFACE}`, `Open ${NOTIFICATIONS}`, "Open Inbox", ...SPACE_PAGES.map(({ label }) => `Open ${label}`), RESTART_SERVER, ...page]))
  expect(labels(true)).not.toContain("Open Webhooks")
  expect(labels(true, true)).toContain("Open Webhooks")
  expect(labels(true)).not.toContain(`Open ${SESSION_HOSTS}`)
  expect(labels(true, false, true)).toContain(`Open ${SESSION_HOSTS}`)
  expect(labels(false, true)).toEqual(["Open Preferences", ...page])
  actions(true).find((action) => action.label === "Open Nodes")!.run()
  actions(true).find((action) => action.label === `Open ${SERVER_SETTINGS}`)!.run()
  expect(shell.openSettings).toHaveBeenCalledTimes(1)
  expect(shell.openNodes).toHaveBeenCalledTimes(1)
  actions(true).find((action) => action.label === `Open ${AGENTS.label}`)!.run()
  expect(openPage).toHaveBeenLastCalledWith(AGENTS)
  actions(true).find((action) => action.label === RESTART_SERVER)!.run()
  expect(shell.askRestart).toHaveBeenCalledTimes(1)
  run("Theme: Dark")
  expect(localStorage.getItem(THEME_KEY)).toBe("dark")
  run("Effects: Reduced")
  expect(localStorage.getItem(EFFECTS_KEY)).toBe("reduced")
})

/** Answers each restart request with the next of `answers`, and records its method and path. */
async function mountRestarts(answers: [number, string][]) {
  const restarts: string[] = []
  const fetch = (input: RequestInfo | URL, init?: RequestInit) => {
    const path = String(input)
    if (path !== RESTART_PATH && path !== MIGRATING_RESTART_PATH) return new Promise<Response>(() => undefined)
    restarts.push(`${init?.method} ${path}`)
    const [status, body] = answers.shift()!
    return Promise.resolve(new Response(body || null, { status }))
  }
  await mount("online", null, null, fetch)
  await openMenu()
  await manage(RESTART_SERVER)
  await settle()
  return restarts
}

const migration = () =>
  [...document.querySelectorAll<HTMLElement>('[role="alertdialog"]')].find((dialog) => dialog.querySelector("h2")?.textContent === MIGRATE_TITLE)

const toastTitles = (toasts: ReturnType<typeof toastsFromNow>) => toasts().map((entry) => "title" in entry && entry.title)

async function confirmMigration(restarts: string[]) {
  await act(async () => document.querySelector<HTMLElement>(CONFIRM_RESTART)!.click())
  await until(() => migration() !== undefined)
  expect(restarts).toEqual([PLAIN_RESTART])
  expect(migration()!.textContent).toContain(MIGRATION_REASON)
}

test.each([
  [ACCEPTED, "", RESTARTING],
  [CONFLICT, BINARY_FAILS, BINARY_FAILS],
  [CONFLICT, HOST_BUSY, HOST_BUSY],
  [CONFLICT, MIGRATION_NOT_FIRST, MIGRATION_NOT_FIRST],
])("Restart server asks first, then asks the server to restart, which answers %p", async (status, body, shown) => {
  const restarts = await mountRestarts([[status, body]])
  expect(restarts).toEqual([])
  const toasts = toastsFromNow()
  await act(async () => document.querySelector<HTMLElement>(CONFIRM_RESTART)!.click())
  await until(() => toasts().length > 0)

  expect(restarts).toEqual([PLAIN_RESTART])
  expect(toastTitles(toasts)).toEqual([shown])
  expect(migration()).toBeUndefined()
})

test.each([
  [ACCEPTED, "", RESTARTING],
  [CONFLICT, HOST_BUSY, HOST_BUSY],
])("a restart that needs a migration shows the server's reason and migrates once confirmed, which answers %p", async (status, body, shown) => {
  const restarts = await mountRestarts([[CONFLICT, MIGRATION_REASON], [status, body]])
  const toasts = toastsFromNow()
  await confirmMigration(restarts)
  expect(toasts()).toEqual([])

  await act(async () => document.querySelector<HTMLElement>(CONFIRM_MIGRATION)!.click())
  await until(() => toasts().length > 0)

  expect(restarts).toEqual([PLAIN_RESTART, MIGRATING_RESTART])
  expect(toastTitles(toasts)).toEqual([shown])
  await settle()
  expect(migration()).toBeUndefined()
})

test("cancelling the migration stops nothing and asks nothing more", async () => {
  const restarts = await mountRestarts([[CONFLICT, MIGRATION_REASON]])
  const toasts = toastsFromNow()
  await confirmMigration(restarts)

  await click([...migration()!.querySelectorAll("button")].find((button) => button.textContent === CANCEL)!)
  await settle()

  expect(migration()).toBeUndefined()
  expect(restarts).toEqual([PLAIN_RESTART])
  expect(toasts()).toEqual([])
})
