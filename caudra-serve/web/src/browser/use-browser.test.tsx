import { afterAll, afterEach, expect, mock, test } from "bun:test"
import { act, useState } from "react"
import { createRoot, type Root } from "react-dom/client"

import { FRAME_FORMAT_VERSION, STREAM_PROTOCOL_VERSION, type BrowserStatus, type ClientMessage, type ServerMessage, type Tab } from "@/browser/schema"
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
const sent: ClientMessage[] = []
const connectedTo: (string | undefined)[] = []
const client = {
  status: async () => STATUS,
  connect: async (_kind: string, events: ViewerEvents, tab?: string) => {
    connectedTo.push(tab)
    tell = events.message
    return { send: (message: ClientMessage) => void sent.push(message), close: NOTHING }
  },
}
const realDiscovery = { ...discovery }
void mock.module("#web/browser/discovery", () => ({ ...realDiscovery, browserFor: () => client, holdDiscovery: () => NOTHING }))
const { useBrowserPage, useConsoleLines } = await import("./use-browser")
type BrowserSession = ReturnType<typeof useBrowserPage>

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  sent.length = 0
  connectedTo.length = 0
})

/** Bun keeps the mock of a module across test files, and those after this one need the real module. */
afterAll(() => void mock.module("#web/browser/discovery", () => realDiscovery))

/** Mounts a page of the browser, or the one it opens while `page` is null, and counts how often it draws. */
async function mountPage(page: string | null = TAB.id, incognito = false) {
  const store = createAppStore({
    fetch: () => new Promise<Response>(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const shown = { shown: null as BrowserSession | null, renders: 0, lines: 0, show: (_page: string) => undefined as void }
  function Lines({ feed }: { feed: BrowserSession["feed"] }) {
    shown.lines = useConsoleLines(feed, TAB.id).length
    return null
  }
  function Page() {
    const [current, show] = useState(page)
    shown.renders++
    shown.show = show
    shown.shown = useBrowserPage(PROJECT, SELF_NODE, current, incognito, NOTHING, NOTHING, NOTHING)
    return <Lines feed={shown.shown.feed} />
  }
  const root = createRoot(document.createElement("div"))
  mounted.push(root)
  await act(async () => root.render(<StoreContext.Provider value={store}><Page /></StoreContext.Provider>))
  return shown
}

test.each([false, true])("a new page asks for a tab, incognito %p", async (incognito) => {
  await mountPage(null, incognito)

  await act(async () => tell({ type: "hello", protocol: STREAM_PROTOCOL_VERSION, frameFormat: FRAME_FORMAT_VERSION, kind: "dom", devtools: false }))

  expect(sent).toContainEqual({ type: "newTab", incognito })
})

test.each([[TAB.id, TAB.id], [null, undefined]])("a page connects to the browser that holds it, page %p", async (page, tab) => {
  await mountPage(page)

  expect(connectedTo).toEqual([tab])
})

const tellTabs = () => act(async () => tell({ type: "tabs", tabs: [structuredClone(TAB)], active: TAB.id }))

test("a tab list told again unchanged leaves the shown tab and its console as they were", async () => {
  const page = await mountPage()
  await tellTabs()
  const { current, feed } = page.shown!
  const { console } = feed.getState()

  await tellTabs()

  expect(page.shown!.current).toBe(current)
  expect(feed.getState().console).toBe(console)
})

test("a tab list told again unchanged, once the page settled, leaves the page undrawn", async () => {
  const page = await mountPage()
  for (let told = 0; told < SETTLING_TELLS; told++) await tellTabs()
  const before = page.renders

  await tellTabs()

  expect(page.renders).toBe(before)
})

test("console messages, the agent's cursor and the page's selection reach their readers without drawing the page", async () => {
  const page = await mountPage()
  for (let told = 0; told < SETTLING_TELLS; told++) await tellTabs()
  const before = page.renders

  await act(async () => {
    tell({ type: "console", tab: TAB.id, entry: { level: "log", text: "hello", url: null, ts: 0 } })
    tell({ type: "console", tab: "elsewhere", entry: { level: "log", text: "hi", url: null, ts: 0 } })
    tell({ type: "agentCursor", tab: TAB.id, x: 1, y: 2, action: "click" })
    tell({ type: "selection", tab: TAB.id, text: "picked" })
  })

  expect(page.lines).toBe(1)
  expect(page.renders).toBe(before)
})

test("the page's cursor reaches the feed without drawing the page, and a tab switch clears it", async () => {
  const page = await mountPage()
  for (let told = 0; told < SETTLING_TELLS; told++) await tellTabs()
  const before = page.renders
  const cursor: ServerMessage = { type: "cursor", tab: TAB.id, cursor: "pointer" }

  await act(async () => tell(cursor))
  const told = page.shown!.feed.getState().pageCursor
  const drawn = page.renders
  await act(async () => page.show("t2"))

  expect([told, drawn]).toEqual([cursor, before])
  expect(page.shown!.feed.getState().pageCursor).toBeNull()
})

const NAVIGATE: ClientMessage = { type: "navigate", url: "https://example.org/" }
const DRIVING = { run: "brn_sign-up", goal: "Sign up", paused: false, waiting: null }

test.each([
  ["sends input to an agent tab a run drives", DRIVING],
  ["sends input to an agent tab no run drives, which the server then gives the user", null],
])("%s", async (_name, driving) => {
  const page = await mountPage()
  await act(async () => {
    tell({ type: "hello", protocol: STREAM_PROTOCOL_VERSION, frameFormat: FRAME_FORMAT_VERSION, kind: "dom", devtools: false })
    tell({ type: "tabs", tabs: [{ ...TAB, owner: "agent", driving }], active: TAB.id })
  })
  sent.length = 0

  act(() => page.shown!.send(NAVIGATE))

  expect(sent).toEqual([NAVIGATE])
})

test("a run's steps and the page size reach the feed without drawing the page", async () => {
  const page = await mountPage()
  for (let told = 0; told < SETTLING_TELLS; told++) await tellTabs()
  const before = page.renders
  const step: ServerMessage = { type: "runStep", tab: TAB.id, run: "brn_sign-up", op: "click", target: [1, 2, 3, 4], top: [], status: "acting" }

  await act(async () => {
    tell(step)
    tell({ type: "viewport", width: 800, height: 600, dpr: 1, mobile: false })
  })

  expect(page.shown!.feed.getState()).toMatchObject({ step, viewport: { width: 800, height: 600 } })
  expect(page.renders).toBe(before)
})
