import { describe, expect, test } from "bun:test"

import { DENSITY_KEY } from "#web/chat/density"
import { CENTER_LAYOUTS_KEY, chatTabId, HOME, HOME_TAB, parseLayouts } from "@/center/model"
import { LAYOUT_PREFIX } from "#web/lib/layout"
import { VISITS_KEY } from "#web/palette/ranking"
import { COMPOSER_STORAGE } from "@/store/composer"
import { migrateStoredIds, STORED_IDS_KEY } from "#web/store/stored-ids"
import { UNSEEN_KEY } from "@/store/status"

const LEGACY = "4Qm8Mfo2VLLqDxkCzGtGv3"
const CURRENT = "ses_0vkjvr2phecyyz4a0pmkzqbyq8"
const OTHER_LEGACY = "CgxAwTw6dq1uTj77zvwSw"
const OTHER_CURRENT = "ses_01m76p5tazeshtsenzrp7h1g4g"
const CHILD = "tsk_review"
const PANEL = JSON.stringify({ panel: "files" })
const HOME_PANEL = JSON.stringify({ panel: "tasks" })

function memoryStorage(entries: Record<string, string>) {
  const items = new Map(Object.entries(entries))
  return {
    items,
    get length() {
      return items.size
    },
    key: (index: number) => [...items.keys()][index] ?? null,
    getItem: (key: string) => items.get(key) ?? null,
    setItem: (key: string, value: string) => void items.set(key, value),
    removeItem: (key: string) => void items.delete(key),
  }
}

function chatLayout(sessions: string[]) {
  const ids = sessions.map(chatTabId)
  return {
    version: 2,
    root: { kind: "group", id: "main" },
    groups: { main: { tabs: [HOME_TAB, ...ids], active: ids[0], recent: [...ids, HOME_TAB], preview: ids[1], pinned: 1 } },
    tabs: { [HOME_TAB]: HOME, ...Object.fromEntries(sessions.map((session, index) => [ids[index], { kind: "chat", session, node: "self" }])) },
    activeGroup: "main",
    chat: ids[0],
  }
}

describe("migrateStoredIds", () => {
  test("spells the session ids each store keeps the way the server does now", () => {
    const storage = memoryStorage({
      [DENSITY_KEY]: JSON.stringify({ [LEGACY]: "compact", [OTHER_CURRENT]: "expanded" }),
      [VISITS_KEY]: JSON.stringify({ [LEGACY]: { count: 1, last: 1 } }),
      [COMPOSER_STORAGE]: JSON.stringify({ [`${LEGACY}/${CHILD}`]: { text: "draft", history: [] } }),
      [UNSEEN_KEY]: JSON.stringify([LEGACY, CURRENT, "home"]),
      [`${LAYOUT_PREFIX}${LEGACY}`]: PANEL,
      [`${LAYOUT_PREFIX}home`]: HOME_PANEL,
    })

    migrateStoredIds(storage)

    expect(Object.fromEntries(storage.items)).toEqual({
      [DENSITY_KEY]: JSON.stringify({ [CURRENT]: "compact", [OTHER_CURRENT]: "expanded" }),
      [VISITS_KEY]: JSON.stringify({ [CURRENT]: { count: 1, last: 1 } }),
      [COMPOSER_STORAGE]: JSON.stringify({ [`${CURRENT}/${CHILD}`]: { text: "draft", history: [] } }),
      [UNSEEN_KEY]: JSON.stringify([CURRENT, "home"]),
      [`${LAYOUT_PREFIX}${CURRENT}`]: PANEL,
      [`${LAYOUT_PREFIX}home`]: HOME_PANEL,
      [STORED_IDS_KEY]: "1",
    })
  })

  test("keeps what the current spelling holds over what the old one did", () => {
    const kept = JSON.stringify({ panel: "chat" })
    const storage = memoryStorage({
      [DENSITY_KEY]: JSON.stringify({ [LEGACY]: "compact", [CURRENT]: "expanded" }),
      [`${LAYOUT_PREFIX}${LEGACY}`]: PANEL,
      [`${LAYOUT_PREFIX}${CURRENT}`]: kept,
    })

    migrateStoredIds(storage)

    expect(storage.getItem(DENSITY_KEY)).toBe(JSON.stringify({ [CURRENT]: "expanded" }))
    expect(storage.getItem(`${LAYOUT_PREFIX}${LEGACY}`)).toBeNull()
    expect(storage.getItem(`${LAYOUT_PREFIX}${CURRENT}`)).toBe(kept)
  })

  test("renames chat tabs in saved center layouts so they still parse", () => {
    const storage = memoryStorage({
      [CENTER_LAYOUTS_KEY]: JSON.stringify({ version: 1, sets: { all: { scope: null, layout: chatLayout([LEGACY, OTHER_LEGACY]), used: 1 } } }),
    })

    migrateStoredIds(storage)

    expect(parseLayouts(storage.getItem(CENTER_LAYOUTS_KEY)).all!.layout).toEqual(chatLayout([CURRENT, OTHER_CURRENT]) as never)
  })

  test("runs once", () => {
    const stored = JSON.stringify({ [LEGACY]: "compact" })
    const storage = memoryStorage({ [STORED_IDS_KEY]: "1", [DENSITY_KEY]: stored })

    migrateStoredIds(storage)

    expect(storage.getItem(DENSITY_KEY)).toBe(stored)
  })
})
