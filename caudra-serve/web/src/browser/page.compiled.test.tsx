import { afterEach, expect, mock, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { join } from "node:path"
import { act, Profiler } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { BrowserStatus, ServerMessage, Tab } from "@/browser/schema"
import { SELF_NODE } from "@/lib/node"
import { appRouter } from "#web/router"
import { createAppStore, StoreContext } from "@/store"
import { importCompiled } from "#web/test/compiled"
import { drawnWith } from "#web/test/drawn"
import type { ViewerEvents } from "./client"
import { Control } from "./control"
import { downloadsLabel } from "./downloads"
import * as discovery from "#web/browser/discovery"
import type { BrowserTab } from "./page"

const PROJECT = "/repo"
const TAB: Tab = { id: "t1", url: "https://example.com/", title: "Example", owner: "user", loading: false, emulating: null, routes: [] as Tab["routes"] } as Tab
const PAGE: BrowserTab = { kind: "browser", node: SELF_NODE, project: PROJECT, page: TAB.id }
const STATUS = { executable: { path: "/bin/chromium", source: "path", flavor: "full" }, refused: null, install: { state: "idle" } } as BrowserStatus
const NOTHING = () => undefined
const DROPPED = 1006
const OTHER_PAGE = `${PROJECT}:t2`
const container = () => document.body

let tell = (_message: ServerMessage) => undefined as void
let close = (_code: number, _reason: string) => undefined as void
const client = {
  status: async () => STATUS,
  connect: async (_kind: string, events: ViewerEvents) => {
    tell = events.message
    close = events.closed
    return { send: NOTHING, close: NOTHING }
  },
}
void mock.module("#web/browser/discovery", () => ({ ...discovery, browserFor: () => client, holdDiscovery: () => NOTHING }))
const { default: BrowserPage } = await importCompiled<typeof import("./page")>(join(import.meta.dir, "page.tsx"))

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

const commits = { count: 0 }

async function mountPage() {
  const store = createAppStore({
    fetch: () => new Promise<Response>(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
  await router.load()
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}>
        <Profiler id="page" onRender={() => commits.count++}><BrowserPage id="browser" tab={PAGE} /></Profiler>
      </StoreContext.Provider>
    </RouterContextProvider>,
  ))
  await act(async () => tell({ type: "tabs", tabs: [TAB], active: TAB.id }))
  return { page: container, store }
}

test("a download leaves the page's toolbar undrawn", async () => {
  const { page: container } = await mountPage()
  const before = drawnWith(container, Control)

  await act(async () => tell({ type: "download", download: { guid: "d1", url: "https://example.com/a.zip", name: "a.zip", state: "inProgress", bytes: 1 } }))

  expect(container.querySelector("[data-testid=browser-downloads]")?.getAttribute("aria-label")).toBe(downloadsLabel(1))
  expect(drawnWith(container, Control)).toBe(before)
})

test("a dropped connection draws the page once, leaving its picks and grabs as they were", async () => {
  await mountPage()
  commits.count = 0

  await act(async () => close(DROPPED, "gone"))

  expect(container().querySelector(".browser-connection")?.textContent).toBe("Reconnecting…")
  expect(commits.count).toBe(1)
})

test("typing an address draws the address bar alone", async () => {
  const { page } = await mountPage()
  const before = drawnWith(page, BrowserPage)
  const address = page.querySelector<HTMLInputElement>('input[aria-label="Browser address"]')!

  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(address, "example.org")
    address.dispatchEvent(new Event("input", { bubbles: true }))
  })

  expect(address.value).toBe("example.org")
  expect(drawnWith(page, BrowserPage)).toBe(before)
})

test("another page falling back to the screencast leaves this page undrawn", async () => {
  const { page, store } = await mountPage()
  const before = drawnWith(page, BrowserPage)

  await act(async () => store.getState().fallbackBrowserView(OTHER_PAGE, "frameFailed"))

  expect(drawnWith(page, BrowserPage)).toBe(before)
})
