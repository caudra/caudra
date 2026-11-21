import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { BrowserStatus, ServerMessage, Tab } from "@/browser/schema"
import { SELF_NODE } from "@/lib/node"
import { createAppStore, StoreContext } from "@/store"
import type { ViewerEvents } from "./client"
import * as discovery from "#web/browser/discovery"

const PROJECT = "/repo"
const TAB: Tab = { id: "t1", url: "https://example.com/", title: "Example", owner: "user", loading: false } as Tab
const STATUS = { executable: { path: "/bin/chromium", source: "path", flavor: "full" }, refused: null } as BrowserStatus
const NOTHING = () => undefined
/** Tabs messages after which React has settled the page, so an unchanged one bails out before drawing. */
const SETTLING_TELLS = 2

let tell = (_message: ServerMessage) => undefined as void
const client = {
  status: async () => STATUS,
  connect: async (_kind: string, events: ViewerEvents) => {
    tell = events.message
    return { send: NOTHING, close: NOTHING }
  },
}
void mock.module("#web/browser/discovery", () => ({ ...discovery, browserFor: () => client, holdDiscovery: () => NOTHING }))
const { useBrowserPage } = await import("./use-browser")
type BrowserSession = ReturnType<typeof useBrowserPage>

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
})

/** Mounts a page of the browser, and counts how often it draws. */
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
  const page = { shown: null as BrowserSession | null, renders: 0 }
  function Page() {
    page.renders++
    page.shown = useBrowserPage(PROJECT, SELF_NODE, TAB.id, NOTHING, NOTHING, NOTHING)
    return null
  }
  const root = createRoot(document.createElement("div"))
  mounted.push(root)
  await act(async () => root.render(<StoreContext.Provider value={store}><Page /></StoreContext.Provider>))
  return page
}

const tellTabs = () => act(async () => tell({ type: "tabs", tabs: [structuredClone(TAB)], active: TAB.id }))

test("a tab list told again unchanged leaves the shown tab and its console as they were", async () => {
  const page = await mountPage()
  await tellTabs()
  const { current, consoleLines } = page.shown!

  await tellTabs()

  expect(page.shown!.current).toBe(current)
  expect(page.shown!.consoleLines).toBe(consoleLines)
})

test("a tab list told again unchanged, once the page settled, leaves the page undrawn", async () => {
  const page = await mountPage()
  for (let told = 0; told < SETTLING_TELLS; told++) await tellTabs()
  const before = page.renders

  await tellTabs()

  expect(page.renders).toBe(before)
})
