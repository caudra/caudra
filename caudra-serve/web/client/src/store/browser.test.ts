import { expect, test } from "bun:test"
import { createStore } from "zustand/vanilla"

import { browserProjectKey } from "@/center/model"
import type { BrowserNews } from "@/events/stream"
import { nodeIdSchema, SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import { createAppStore, type AppState, type TokenStorage } from "@/store"
import { createBrowserSlice, MAX_RECENTS, RECENTS_KEY } from "@/store/browser"
import { TEST_PAGE } from "@/test/page"

const PROJECT = "/repo"

function news(title: string): BrowserNews {
  return {
    node: SELF_NODE,
    project: PROJECT,
    running: true,
    tabs: [{ id: "t1", url: "https://example.com/", title, owner: "user", loading: false }],
    install: { state: "idle" },
  } as BrowserNews
}

function store() {
  return createAppStore({
    page: TEST_PAGE,
    fetch: () => new Promise<Response>(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
}

test("hearing the browser news it already has leaves the store's news as it was", () => {
  const app = store()
  app.getState().hearBrowser(news("Example"))
  const before = app.getState().browserNews

  app.getState().hearBrowser(news("Example"))

  expect(app.getState().browserNews).toBe(before)
})

test("news of a retitled page keeps the install it repeats", () => {
  const app = store()
  app.getState().hearBrowser(news("Example"))
  const [before] = Object.values(app.getState().browserNews)

  app.getState().hearBrowser(news("Retitled"))

  const [after] = Object.values(app.getState().browserNews)
  expect(after!.tabs[0]!.title).toBe("Retitled")
  expect(after!.install).toBe(before!.install)
})
const REMOTE = testNodeId("remote")
const HOME = { url: "http://localhost:5173/", title: "App" }
const DOCS = { url: "http://localhost:3000/docs", title: "Docs" }

function memoryStorage(): TokenStorage {
  const values = new Map<string, string>()
  return {
    getItem: (key) => values.get(key) ?? null,
    setItem: (key, value) => void values.set(key, value),
    removeItem: (key) => void values.delete(key),
  }
}

const browserStore = (storage: TokenStorage) => createStore<AppState>()((...args) => createBrowserSlice(storage)(...args) as AppState)
const recents = (store: ReturnType<typeof browserStore>, node = SELF_NODE) => store.getState().browserRecents[browserProjectKey(node, PROJECT)]

test("a page seen again moves to the front with its new title, and the list survives a reload", () => {
  const storage = memoryStorage()
  const store = browserStore(storage)
  store.getState().recordBrowserPage(SELF_NODE, PROJECT, HOME)
  store.getState().recordBrowserPage(SELF_NODE, PROJECT, DOCS)
  store.getState().recordBrowserPage(SELF_NODE, PROJECT, { ...HOME, title: "App, renamed" })

  expect(recents(store)).toEqual([{ ...HOME, title: "App, renamed" }, DOCS])
  expect(recents(browserStore(storage))).toEqual(recents(store))
})

test("the list keeps the newest pages only", () => {
  const store = browserStore(memoryStorage())
  for (let index = 0; index <= MAX_RECENTS; index++) store.getState().recordBrowserPage(SELF_NODE, PROJECT, { url: `http://localhost:${4000 + index}/`, title: "" })

  expect(recents(store)).toHaveLength(MAX_RECENTS)
  expect(recents(store)?.[0]?.url).toBe(`http://localhost:${4000 + MAX_RECENTS}/`)
})

test.each(["about:blank", "chrome://version", "data:text/html,hi", "javascript:void(0)"])("%s is not worth opening again", (url) => {
  const store = browserStore(memoryStorage())
  store.getState().recordBrowserPage(SELF_NODE, PROJECT, { url, title: "" })
  expect(recents(store)).toBeUndefined()
})

test("each machine's project keeps its own pages", () => {
  const store = browserStore(memoryStorage())
  store.getState().recordBrowserPage(SELF_NODE, PROJECT, HOME)
  store.getState().recordBrowserPage(REMOTE, PROJECT, DOCS)

  expect(recents(store)).toEqual([HOME])
  expect(recents(store, REMOTE)).toEqual([DOCS])
})

test("a list saved under a machine's key fingerprint comes back under its node id", () => {
  const fingerprint = "aLRxlCJBsQD_nG7nv3s6O5meCw9QWEyLt6OaKRAMFo0"
  const storage = memoryStorage()
  storage.setItem(RECENTS_KEY, JSON.stringify({ [`${fingerprint}/${encodeURIComponent(PROJECT)}`]: [DOCS] }))

  expect(recents(browserStore(storage), nodeIdSchema.parse(fingerprint))).toEqual([DOCS])
})

test("storage that refuses reads and writes keeps the list in memory", () => {
  const refusing: TokenStorage = {
    getItem: () => {
      throw new Error("denied")
    },
    setItem: () => {
      throw new Error("denied")
    },
    removeItem: () => undefined,
  }
  const store = browserStore(refusing)
  store.getState().recordBrowserPage(SELF_NODE, PROJECT, HOME)
  expect(recents(store)).toEqual([HOME])
})

test("a stored list in another shape reads as empty", () => {
  const storage = memoryStorage()
  storage.setItem(RECENTS_KEY, JSON.stringify({ [browserProjectKey(SELF_NODE, PROJECT)]: "not a list" }))
  expect(browserStore(storage).getState().browserRecents).toEqual({})
})
