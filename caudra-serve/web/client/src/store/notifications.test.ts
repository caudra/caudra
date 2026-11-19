import { expect, test } from "bun:test"

import { SELF_NODE } from "@/lib/node"
import { NOTIFICATIONS_PATH, SESSION_MUTED, sessionNotificationsPath } from "@/push/policy"
import { createAppStore, SETTINGS_UNKNOWN, type AppStore } from "@/store"
import { TEST_PAGE } from "@/test/page"

const SESSION = "ses_quiet"
const BERLIN = "Europe/Berlin"
const LISBON = "Europe/Lisbon"
const NIGHT = 22 * 60
const MORNING = 7 * 60
const NOT_FOUND = 404
const OFFLINE = "Network request failed"
const MUTED = { muted: true, snoozedUntil: null }

interface Sent {
  method: string
  path: string
  body: unknown
}

function store(answer: (sent: Sent) => Response | Promise<Response>): { app: AppStore; sent: Sent[]; undos: (() => Promise<void>)[] } {
  const sent: Sent[] = []
  const undos: (() => Promise<void>)[] = []
  const app = createAppStore({
    page: TEST_PAGE,
    fetch: (async (path: string, init?: RequestInit) => {
      const request = { method: init?.method ?? "GET", path, body: init?.body ? JSON.parse(String(init.body)) : null }
      sent.push(request)
      return answer(request)
    }) as typeof globalThis.fetch,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
    notify: { message: () => {}, error: () => {}, update: () => {}, undo: (_, undo) => undos.push(undo) },
  })
  return { app, sent, undos }
}

/** A server that keeps what it is sent, as the routes answer it back. */
function keeper(timeZone: string) {
  let policy: unknown = { quiet_hours: { start: NIGHT, end: MORNING, time_zone: timeZone }, completions: "digest" }
  return (sent: Sent) => {
    if (sent.path === NOTIFICATIONS_PATH && sent.method === "PUT") policy = sent.body
    if (sent.path === NOTIFICATIONS_PATH) return Response.json({ ...(policy as object), sessions: [] })
    const setting = sent.body as { muted: boolean; snoozed_until: number | null }
    return Response.json({ node: SELF_NODE, session: SESSION, ...setting })
  }
}

test("quiet hours follow the phone into another time zone", async () => {
  const { app, sent } = store(keeper(BERLIN))

  await app.getState().refreshNotifications(LISBON)

  expect(sent.map(({ method }) => method)).toEqual(["GET", "PUT"])
  expect(app.getState().notifications?.policy).toEqual({ quietHours: { start: NIGHT, end: MORNING, timeZone: LISBON }, completions: "digest" })
})

test("quiet hours in the phone's own time zone are left alone", async () => {
  const { app, sent } = store(keeper(BERLIN))

  await app.getState().refreshNotifications(BERLIN)

  expect(sent).toHaveLength(1)
})

test("a mute is kept and undone", async () => {
  const { app, sent, undos } = store(keeper(BERLIN))
  await app.getState().refreshNotifications(BERLIN)

  await app.getState().setSessionNotifications(SESSION, MUTED, SESSION_MUTED)
  expect(app.getState().notifications?.sessions[SESSION]).toEqual(MUTED)

  await undos[0]!()

  expect(app.getState().notifications?.sessions[SESSION]).toBeUndefined()
  expect(sent.slice(1)).toEqual([
    { method: "PUT", path: sessionNotificationsPath(SELF_NODE, SESSION), body: { muted: true, snoozed_until: null } },
    { method: "PUT", path: sessionNotificationsPath(SELF_NODE, SESSION), body: { muted: false, snoozed_until: null } },
  ])
})

test("a server without notification settings leaves them unknown", async () => {
  const { app } = store(() => new Response("", { status: NOT_FOUND }))

  await app.getState().refreshNotifications(BERLIN)

  expect(app.getState().notifications).toBeNull()
  expect(app.getState().notificationsProblem).toBe("unsupported")
})

test("a read that started before a change cannot undo it", async () => {
  const keep = keeper(BERLIN)
  const stale: (() => void)[] = []
  let reads = 0
  const { app } = store((sent) => {
    if (sent.method === "GET" && ++reads > 1) {
      const earlier = keep(sent)
      return new Promise<Response>((resolve) => stale.push(() => resolve(earlier)))
    }
    return keep(sent)
  })
  await app.getState().refreshNotifications(BERLIN)

  const reading = app.getState().refreshNotifications(BERLIN)
  await app.getState().setSessionNotifications(SESSION, MUTED, SESSION_MUTED)
  stale[0]!()
  await reading

  expect(app.getState().notifications?.sessions[SESSION]).toEqual(MUTED)
})

test("settings that never loaded refuse changes until a read succeeds", async () => {
  let online = false
  const keep = keeper(BERLIN)
  const { app, sent } = store((request) => {
    if (!online) throw new TypeError(OFFLINE)
    return keep(request)
  })

  await app.getState().refreshNotifications(BERLIN)

  expect(app.getState().notifications).toBeNull()
  expect(app.getState().notificationsProblem).toBe("failed")
  await expect(app.getState().setNotificationPolicy({ quietHours: null, completions: "sound" })).rejects.toThrow(SETTINGS_UNKNOWN)
  await expect(app.getState().setSessionNotifications(SESSION, MUTED, SESSION_MUTED)).rejects.toThrow(SETTINGS_UNKNOWN)
  expect(sent.filter(({ method }) => method === "PUT")).toEqual([])

  online = true
  await app.getState().refreshNotifications(BERLIN)

  expect(app.getState().notificationsProblem).toBeNull()
  expect(app.getState().notifications?.policy.completions).toBe("digest")
})
