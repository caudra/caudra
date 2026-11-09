import { expect, test } from "bun:test"

import { CENTER_LAYOUT_KEY, CHAT_TAB, DEFAULT_LAYOUT, groupOrder, tabId, type CenterTab } from "@/center/model"
import { SELF_NODE } from "@/lib/node"
import { createAppStore, terminalTab, type TokenStorage } from "@/store"

const TERMINAL = terminalTab(4, SELF_NODE)
const PAGE: CenterTab = { kind: "browser", node: SELF_NODE, project: "app", page: "page-1" }
const SESSION = "s1"

function memoryStorage(): TokenStorage & { items: Map<string, string> } {
  const items = new Map<string, string>()
  return {
    items,
    getItem: (key) => items.get(key) ?? null,
    setItem: (key, value) => void items.set(key, value),
    removeItem: (key) => void items.delete(key),
  }
}

const refusingStorage: TokenStorage = {
  getItem: () => {
    throw new Error("storage is off")
  },
  setItem: () => {
    throw new Error("storage is full")
  },
  removeItem: () => undefined,
}

function store(storage: TokenStorage) {
  return createAppStore({
    fetch: async () => Response.json([]),
    storage,
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
}

test("a split layout comes back in the next page this browser opens", () => {
  const storage = memoryStorage()
  const first = store(storage)
  first.getState().openCenterTab(TERMINAL)
  first.getState().splitCenterTab(tabId(TERMINAL), "main", "right")

  const second = store(storage).getState().center

  expect(second).toEqual(first.getState().center)
  expect(groupOrder(second.root)).toHaveLength(2)
})

test("the session a browser tab adds to comes back in the next page", () => {
  const storage = memoryStorage()
  const first = store(storage)
  first.getState().openCenterTab(PAGE)
  first.getState().setBrowserTarget(tabId(PAGE), SESSION)

  expect(store(storage).getState().center.tabs[tabId(PAGE)]).toEqual({ ...PAGE, target: SESSION })
})

test("storage that refuses leaves the layout working for this page", () => {
  const center = store(refusingStorage)

  center.getState().openCenterTab(TERMINAL, { focus: true })

  expect(center.getState().center.groups.main!.tabs).toEqual([CHAT_TAB, tabId(TERMINAL)])
})

test("an action that changes nothing writes nothing", () => {
  const storage = memoryStorage()
  const center = store(storage)

  center.getState().focusCenterTab(CHAT_TAB)
  center.getState().dropCenterTab(CHAT_TAB)

  expect(storage.items.has(CENTER_LAYOUT_KEY)).toBe(false)
  expect(center.getState().center).toBe(DEFAULT_LAYOUT)
})
