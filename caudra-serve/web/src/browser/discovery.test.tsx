import { afterEach, expect, mock, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { tabId } from "@/center/model"
import type { BrowserNews } from "@/events/stream"
import { SELF_NODE } from "@/lib/node"
import { appRouter } from "#web/router"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import { holdDiscovery, useBrowserDiscovery } from "./discovery"
import type { BrowserTab } from "./page"
import type { Tab } from "@/browser/schema"

const PROJECT = "app"
const SHOWN: BrowserTab = { kind: "browser", node: SELF_NODE, project: PROJECT, page: "page-1" }
const OPENED: BrowserTab = { ...SHOWN, page: "page-2" }

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []
const realFetch = globalThis.fetch

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  globalThis.fetch = realFetch
})

const page = (id: string): Tab => ({
  id,
  url: "http://localhost:5173/",
  title: id,
  loading: false,
  favicon: null,
  owner: "user",
  incognito: false,
  active: false,
  canBack: false,
  canForward: false,
  dialog: null,
  fileChooser: null,
  driving: null,
  blocked: 0,
  hold: null,
  approval: null,
  emulating: null,
  routes: [],
})

const news = (pages: string[]): BrowserNews => ({
  node: SELF_NODE,
  project: PROJECT,
  running: true,
  profile: null,
  tabs: pages.map(page),
  install: { state: "idle" },
})

function Discovery() {
  useBrowserDiscovery()
  return null
}

/** The discovery of a page whose layout shows `SHOWN`, over a server whose
 * event stream told `told`, and the browser requests it made. */
async function mount(told: BrowserNews): Promise<{ store: AppStore; asked: () => number }> {
  const asked = mock(() => new Promise<Response>(() => undefined))
  globalThis.fetch = asked as unknown as typeof globalThis.fetch
  const store = createAppStore({
    fetch: () => new Promise<Response>(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.setState({ connection: "online" })
  store.getState().openCenterTab(SHOWN)
  store.getState().hearBrowser(told)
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
          <Discovery />
        </StoreContext.Provider>
      </RouterContextProvider>
    )
  )
  return { store, asked: () => asked.mock.calls.length }
}

test("a page the event stream tells of gets its tab, without asking the browser", async () => {
  const { store, asked } = await mount(news([SHOWN.page, OPENED.page]))

  expect(Object.keys(store.getState().center.tabs)).toContain(tabId(OPENED))
  expect(asked()).toBe(0)
})

test("a page the event stream no longer tells of loses its tab", async () => {
  const { store } = await mount(news([SHOWN.page, OPENED.page]))

  act(() => store.getState().hearBrowser(news([SHOWN.page])))

  expect(Object.keys(store.getState().center.tabs)).not.toContain(tabId(OPENED))
  expect(Object.keys(store.getState().center.tabs)).toContain(tabId(SHOWN))
})

test("a page the event stream tells of while a viewer is open gets its tab", async () => {
  const { store, asked } = await mount(news([SHOWN.page]))
  const release = holdDiscovery(SELF_NODE, PROJECT)

  try {
    act(() => store.getState().hearBrowser(news([SHOWN.page, OPENED.page])))

    expect(Object.keys(store.getState().center.tabs)).toContain(tabId(OPENED))
    expect(asked()).toBe(0)
  } finally {
    release()
  }
})
