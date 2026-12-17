import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, useEffect, useRef, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { AppSummary } from "@/apps/api"
import { RUN_ID, summary } from "@/apps/fixture"
import { HEALTH } from "@/apps/text"
import { APPS, AppsLauncher, MANAGE_APPS, NO_UI_APPS, RETRY } from "#web/apps/apps-list"
import { SidebarProvider, useSidebar } from "#web/components/ui/sidebar"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { appRouter } from "#web/router"
import { createAppStore, StoreContext, type AppStore } from "@/store"

const LAUNCHER = '[data-testid="apps-launcher"]'
const ITEM = '[data-testid="apps-list-item"]'
const LISTING_ERROR = "The server did not answer."
const WITH_UI = summary({ name: "triage", ui: true })
const QUIET = summary({ name: "quiet" })
const FAILING = summary({ name: "failing", health: "failing", reasons: [{ kind: "run_failed", run: RUN_ID, tool: "post", status: "failed", error: "script", finished_at: 1 }] })

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  mock.restore()
})

function PhoneSidebar() {
  const { isMobile, openMobile, setOpenMobile } = useSidebar()
  const opened = useRef(false)
  useEffect(() => {
    if (!isMobile || opened.current) return
    opened.current = true
    setOpenMobile(true)
  }, [isMobile, setOpenMobile])
  return <output data-testid="sidebar-open">{String(openMobile)}</output>
}

async function mount(apps: AppSummary[] | null, { error = null, connection = "online", probe = null }: { error?: string | null; connection?: "online" | "unreachable"; probe?: ReactNode } = {}) {
  const store: AppStore = createAppStore({
    fetch: () => new Promise<Response>(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const openCenterTab = mock()
  const refreshApps = mock(async () => undefined)
  store.setState({ connection, appsListing: apps, appsError: error, openCenterTab, refreshApps })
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
              <AppsLauncher />
              {probe}
            </SidebarProvider>
          </TooltipProvider>
        </StoreContext.Provider>
      </RouterContextProvider>
    )
  )
  return { router, openCenterTab, refreshApps }
}

const launcher = () => document.querySelector<HTMLElement>(LAUNCHER)
const items = () => [...document.querySelectorAll<HTMLElement>(ITEM)]
const menuItem = (name: string) => [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((item) => item.textContent!.startsWith(name))!

async function openMenu() {
  await act(async () => {
    launcher()!.focus()
    launcher()!.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0 }))
  })
}

async function select(item: HTMLElement) {
  await act(async () => {
    item.focus()
    item.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, key: "Enter" }))
  })
}

test.each([
  ["has not listed its apps", null],
  ["runs no app", []],
])("the launcher takes no room while the server %s", async (_, apps) => {
  await mount(apps)
  expect(launcher()).toBeNull()
})

test("the launcher lists the apps with a UI and those that need the user, the least healthy first", async () => {
  await mount([WITH_UI, QUIET, FAILING])
  expect(launcher()!.getAttribute("aria-label")).toBe(`${APPS}, 1 needs attention`)
  expect(launcher()!.querySelector<HTMLElement>('[data-testid="apps-launcher-health"]')!.dataset.health).toBe("failing")
  expect(document.querySelector(ITEM)).toBeNull()

  await openMenu()

  expect(items().map((item) => item.dataset.app)).toEqual([FAILING.name, WITH_UI.name])
  expect(items()[0]!.textContent).toContain(HEALTH.failing.label)
  expect(items()[1]!.textContent).toBe(WITH_UI.name)
})

test("an app with a UI opens in a focused tab that keeps the keyboard", async () => {
  const { openCenterTab } = await mount([WITH_UI])
  await openMenu()

  await select(items()[0]!)

  expect(openCenterTab).toHaveBeenCalledWith({ kind: "app", app: WITH_UI.name }, { group: undefined, focus: true })
  expect(document.querySelector('[role="menu"]')).toBeNull()
  expect(document.activeElement).not.toBe(launcher())
})

test.each([
  ["an app without a UI that needs the user opens its page", () => items()[0]!, `/hub/apps/${FAILING.name}`],
  [`${MANAGE_APPS} opens the Apps page`, () => menuItem(MANAGE_APPS), "/hub/apps"],
])("%s", async (_, item, path) => {
  const { router, openCenterTab } = await mount([FAILING])
  await openMenu()

  await select(item())

  expect(router.state.location.pathname).toBe(path)
  expect(openCenterTab).not.toHaveBeenCalled()
})

test("with no app to launch, the list says so and still offers the Apps page", async () => {
  await mount([QUIET])
  expect(launcher()!.getAttribute("aria-label")).toBe(APPS)
  await openMenu()
  expect(document.querySelector('[data-testid="apps-list-empty"]')!.textContent).toBe(NO_UI_APPS)
  expect(menuItem(MANAGE_APPS)).toBeDefined()
})

test("a failed listing shows on the launcher and in the list, which retries without closing", async () => {
  const { refreshApps } = await mount(null, { error: LISTING_ERROR })
  expect(launcher()!.querySelector<HTMLElement>('[data-testid="apps-launcher-health"]')!.dataset.health).toBe("failing")
  await openMenu()
  expect(document.querySelector('[role="alert"]')!.textContent).toBe(LISTING_ERROR)
  const before = refreshApps.mock.calls.length

  await select(menuItem(RETRY))

  expect(refreshApps).toHaveBeenCalledTimes(before + 1)
  expect(document.querySelector('[role="menu"]')).not.toBeNull()
})

test("on a phone, an app opened from the list closes the sidebar over it", async () => {
  spyOn(window, "matchMedia").mockImplementation((query) => ({ matches: true, media: query, addEventListener: () => {}, removeEventListener: () => {} }) as unknown as MediaQueryList)
  await mount([WITH_UI], { probe: <PhoneSidebar /> })
  expect(document.querySelector('[data-testid="sidebar-open"]')!.textContent).toBe("true")
  await openMenu()

  await select(items()[0]!)

  expect(document.querySelector('[data-testid="sidebar-open"]')!.textContent).toBe("false")
})

test("offline, the list shows the apps but opens none", async () => {
  await mount([WITH_UI], { connection: "unreachable" })
  await openMenu()
  for (const item of [items()[0]!, menuItem(MANAGE_APPS)]) expect(item.hasAttribute("data-disabled")).toBe(true)
})
