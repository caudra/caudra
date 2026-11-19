import { expect, test } from "bun:test"

import type { SessionStatus } from "@/events/stream"
import { SELF_NODE } from "@/lib/node"
import { lookPath, SEEN_PATH } from "@/sessions/seen"
import { createAppStore, type AppStore } from "@/store"
import { TEST_PAGE } from "@/test/page"

const SINCE = Date.UTC(2026, 10, 19, 9)
const LOOKED_AT = SINCE + 60_000
const SESSION = "ses_seen"
const GONE = "ses_gone"
const NOT_FOUND = 404
/** Enough turns of the event loop for a request to reach the store. */
const TURNS = 20

interface Sent {
  method: string
  path: string
}

function store(answer: (sent: Sent) => Response): { app: AppStore; sent: Sent[] } {
  const sent: Sent[] = []
  const app = createAppStore({
    page: TEST_PAGE,
    fetch: (async (path: string, init?: RequestInit) => {
      const request = { method: init?.method ?? "GET", path }
      sent.push(request)
      return answer(request)
    }) as typeof globalThis.fetch,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  return { app, sent }
}

async function settle() {
  for (let turn = 0; turn < TURNS; turn++) await Promise.resolve()
}

function status(state: SessionStatus["state"]): SessionStatus {
  return { session: SESSION, state, subagents: [], more: 0, holder: "server" }
}

const keeper = ({ method }: Sent) => (method === "PUT" ? Response.json({ at: LOOKED_AT }) : Response.json({ since: SINCE, seen: [] }))

test("a look is sent once per change of the session, and what the server answered is kept", async () => {
  const { app, sent } = store(keeper)
  await app.getState().refreshLooked()
  app.setState({ known: { [SESSION]: { id: SESSION, cwd: "/work", title: null, name: SESSION, updatedAt: new Date(SINCE).toISOString() } } })

  app.getState().markLooked(SESSION)
  await settle()
  app.getState().markLooked(SESSION)
  await settle()

  expect(sent).toEqual([
    { method: "GET", path: SEEN_PATH },
    { method: "PUT", path: lookPath(SELF_NODE, SESSION) },
  ])
  expect(app.getState().looked).toEqual({ since: SINCE, at: { [SESSION]: LOOKED_AT } })
})

test("a server that keeps no looks is asked once and then left alone", async () => {
  const { app, sent } = store(() => new Response(null, { status: NOT_FOUND }))

  await app.getState().refreshLooked()
  app.getState().markLooked(SESSION)
  await app.getState().refreshLooked()

  expect(sent).toHaveLength(1)
  expect(app.getState().looked).toBeNull()
})

test("a look the server refuses for one unknown session leaves looks on for the others", async () => {
  const { app, sent } = store((request) => (request.path === lookPath(SELF_NODE, GONE) ? new Response(null, { status: NOT_FOUND }) : keeper(request)))
  await app.getState().refreshLooked()

  app.getState().markLooked(GONE)
  await settle()
  app.getState().markLooked(SESSION)
  await settle()
  await app.getState().refreshLooked()

  expect(sent).toEqual([
    { method: "GET", path: SEEN_PATH },
    { method: "PUT", path: lookPath(SELF_NODE, GONE) },
    { method: "PUT", path: lookPath(SELF_NODE, SESSION) },
    { method: "GET", path: SEEN_PATH },
  ])
  expect(app.getState().looked).not.toBeNull()
})

test("a chat left after its turn ended counts as looked at, on the server", async () => {
  const { app, sent } = store(keeper)
  app.setState({ activeSessionId: SESSION, statuses: { [SESSION]: status("working") } })
  await settle()
  const opened = sent.length

  app.setState({ statuses: { [SESSION]: status("idle") } })
  await settle()

  expect(sent.slice(opened)).toEqual([{ method: "PUT", path: lookPath(SELF_NODE, SESSION) }])
})

test("a wait is timed from when the page first heard it, and forgotten once answered", () => {
  const { app } = store(keeper)

  app.setState({ statuses: { [SESSION]: status({ blocked: "permission" }) } })
  const heard = app.getState().heardWaiting[SESSION]
  app.setState({ statuses: { [SESSION]: status({ blocked: "permission" }) } })
  const still = app.getState().heardWaiting[SESSION]
  app.setState({ statuses: { [SESSION]: status("working") } })

  expect(heard).toBeNumber()
  expect(still).toBe(heard!)
  expect(app.getState().heardWaiting).toEqual({})
})
