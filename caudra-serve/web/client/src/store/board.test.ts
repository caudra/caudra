import { expect, test } from "bun:test"

import { CENTER_LAYOUTS_KEY } from "@/center/model"
import { TEST_PAGE } from "@/test/page"
import { SELF_NODE } from "@/lib/node"
import type { ListedSession } from "@/sessions/api"
import { createAppStore, type TokenStorage } from "@/store"
import { CARD_LINK_TTL_MS, CARD_LINKS_KEY, type CardLaunch, type CardOrigin } from "@/store/board"

const SESSION = "launched-session"
const CARD = "card-1"
const ORIGIN: CardOrigin = { worktree: { node: SELF_NODE, worktree: "main" }, card: CARD }
const CWD = "/work/app"
const DRAFT = "Work on the card"
const TITLE = "Fix the login form"
const LAUNCH: CardLaunch = { origin: ORIGIN, title: TITLE, text: DRAFT, fresh: true }
const LINK_PATH = "/board/card/link"
const UNAVAILABLE = 503
const NOT_FOUND = 404
const BOARD = { repository: "/work/app/.git", clock: 1, lanes: [], cards: [] }

function memoryStorage(): TokenStorage & { items: Map<string, string> } {
  const items = new Map<string, string>()
  return {
    items,
    getItem: (key) => items.get(key) ?? null,
    setItem: (key, value) => void items.set(key, value),
    removeItem: (key) => void items.delete(key),
  }
}

/** A store whose link requests `answer` answers, counting them. */
function store(storage: TokenStorage, answer: () => Response) {
  const links: unknown[] = []
  const app = createAppStore({
    page: TEST_PAGE,
    fetch: async (input, init) => {
      if (!String(input).endsWith(LINK_PATH)) return new Promise(() => undefined)
      links.push(JSON.parse(String(init?.body)))
      return answer()
    },
    storage,
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  return { app, links }
}

/** Starts a session from the card and saves it to the session list. */
function launch(app: ReturnType<typeof store>["app"]) {
  app.getState().launchFromCard(LAUNCH, CWD)
  const tab = Object.keys(app.getState().cardLaunches)[0]!
  app.getState().launchedSession(tab, SESSION)
}

function listed(app: ReturnType<typeof store>["app"]) {
  app.setState({ known: { ...app.getState().known, [SESSION]: { id: SESSION } as ListedSession } })
}

async function settled() {
  for (let turn = 0; turn < 10; turn += 1) await Promise.resolve()
}

test("a card launch opens a new session tab in the card's checkout, keeps its card and prompt in memory, and owes the card alone its link", () => {
  const storage = memoryStorage()
  const { app } = store(storage, () => Response.json(BOARD))
  app.getState().launchFromCard(LAUNCH, CWD)

  const [tab, launched] = Object.entries(app.getState().cardLaunches)[0]!
  expect(launched).toEqual(LAUNCH)
  expect(app.getState().center.tabs[tab]).toMatchObject({ kind: "chat-new", node: SELF_NODE, cwd: CWD })
  expect(storage.items.get(CENTER_LAYOUTS_KEY)).toContain(CWD)
  expect([...storage.items.values()].some(value => value.includes(DRAFT) || value.includes(TITLE))).toBe(false)

  app.getState().launchedSession(tab, SESSION)
  expect(app.getState().cardLaunches).toEqual({})
  expect(JSON.parse(storage.items.get(CARD_LINKS_KEY)!)).toEqual({ [SESSION]: { ...ORIGIN, at: expect.any(Number) } })
})

test("a launch's link outlives a reload and a failed try, and goes once the server makes it", async () => {
  const storage = memoryStorage()
  const first = store(storage, () => new Response(null, { status: UNAVAILABLE }))
  launch(first.app)
  listed(first.app)
  await settled()
  expect(first.links).toHaveLength(1)
  expect(Object.keys(first.app.getState().cardLinks)).toEqual([SESSION])

  const second = store(storage, () => Response.json(BOARD))
  listed(second.app)
  await settled()

  expect(second.links).toEqual([{ card: CARD, session: SESSION, launched: true }])
  expect(second.app.getState().cardLinks).toEqual({})
  expect(JSON.parse(storage.items.get(CARD_LINKS_KEY)!)).toEqual({})
})

test("a link the server refuses for good is dropped", async () => {
  const storage = memoryStorage()
  const { app, links } = store(storage, () => Response.json({ error: "card is gone" }, { status: NOT_FOUND }))
  launch(app)
  listed(app)
  await settled()

  expect(links).toHaveLength(1)
  expect(app.getState().cardLinks).toEqual({})
})

test("a deleted session's waiting link is forgotten and never sent", async () => {
  const storage = memoryStorage()
  const { app, links } = store(storage, () => Response.json(BOARD))
  launch(app)
  app.getState().forgetCardLink(SESSION)
  listed(app)
  await settled()

  expect(links).toEqual([])
  expect(app.getState().cardLinks).toEqual({})
  expect(JSON.parse(storage.items.get(CARD_LINKS_KEY)!)).toEqual({})
})

test("a session started from a card outside a tab is linked to it once listed, and only once", async () => {
  const { app, links } = store(memoryStorage(), () => Response.json(BOARD))
  app.getState().owesCardLink(ORIGIN, SESSION)
  await settled()
  expect(links).toEqual([])

  listed(app)
  listed(app)
  await settled()

  expect(links).toEqual([{ card: CARD, session: SESSION, launched: true }])
  expect(app.getState().cardLinks).toEqual({})
})

test("a link waiting longer than a day is forgotten at load", () => {
  const storage = memoryStorage()
  storage.setItem(CARD_LINKS_KEY, JSON.stringify({ [SESSION]: { ...ORIGIN, at: Date.now() - CARD_LINK_TTL_MS - 1 } }))

  expect(store(storage, () => Response.json(BOARD)).app.getState().cardLinks).toEqual({})
})
