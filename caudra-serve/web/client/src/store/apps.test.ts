import { expect, test } from "bun:test"

import { APPS_PATH, type AppSummary } from "@/apps/api"
import type { CenterTab, OpenOptions } from "@/center/model"
import { TEST_PAGE } from "@/test/page"
import { createAppStore, type TokenStorage } from "@/store"
import { APP_OPEN_QUIET_MS, appOpener } from "@/store/apps"

const APP = "tracker"
const OTHER_APP = "standup"
const SESSION = "s-shown"
const OTHER_SESSION = "s-elsewhere"
const REVISION = "r1"
const NEXT_REVISION = "r2"

const storage: TokenStorage = { getItem: () => null, setItem: () => {}, removeItem: () => {} }

function summary(name: string, revision: string): AppSummary {
  return { name, description: "", revision, ui: true, tools: [], shadowed: false, health: "ok", reasons: [], last_run: null, running: null, changes_at: null, next_fire: null, paused_triggers: 0 }
}

/** A store whose app listings wait until the test answers them, each with `apps`. */
function store() {
  const listings: ((apps: ReturnType<typeof summary>[]) => void)[] = []
  const app = createAppStore({
    page: TEST_PAGE,
    fetch: (input) => {
      if (String(input) !== APPS_PATH) return new Promise(() => undefined)
      return new Promise((resolve) => listings.push((apps) => resolve(Response.json({ apps }))))
    },
    storage,
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  return { app, listings }
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 0))

test("changes heard while the list is unknown list it once, after the listing in flight", async () => {
  const { app, listings } = store()
  void app.getState().refreshApps()
  void app.getState().refreshApps()
  for (const name of [APP, OTHER_APP]) app.getState().hearAppChange({ app: name, revision: REVISION, state_clock: 0 })
  await settle()
  expect(listings).toHaveLength(1)
  listings[0]!([summary(APP, REVISION)])
  await settle()
  expect(listings).toHaveLength(2)
  listings[1]!([summary(APP, REVISION), summary(OTHER_APP, REVISION)])
  await settle()
  expect(listings).toHaveLength(2)
  expect(app.getState().appsListing).toEqual({ kind: "listed", apps: [summary(APP, REVISION), summary(OTHER_APP, REVISION)] })
})

test("a removed app leaves the list without listing it again", async () => {
  const { app, listings } = store()
  void app.getState().refreshApps()
  await settle()
  listings[0]!([summary(APP, REVISION), summary(OTHER_APP, REVISION)])
  await settle()
  app.getState().hearAppChange({ app: APP, revision: REVISION, state_clock: 1 })
  app.getState().hearAppChange({ app: APP, revision: null, state_clock: null })
  await settle()
  expect(listings).toHaveLength(1)
  expect(app.getState().appsListing).toEqual({ kind: "listed", apps: [summary(OTHER_APP, REVISION)] })
  expect(app.getState().appChanges).toEqual({})
})

test("a stream's snapshot drops the apps it lacks and lists once when one moved", async () => {
  const { app, listings } = store()
  void app.getState().refreshApps()
  await settle()
  listings[0]!([summary(APP, REVISION), summary(OTHER_APP, REVISION)])
  await settle()
  const moved = { app: APP, revision: NEXT_REVISION, state_clock: 3 }
  app.getState().hearApps([moved])
  await settle()
  expect(app.getState().appsListing).toEqual({ kind: "listed", apps: [summary(APP, REVISION)] })
  expect(app.getState().appChanges).toEqual({ [APP]: moved })
  expect(listings).toHaveLength(2)
})

function opener(activeSessionId: string | null) {
  const opened: [CenterTab, OpenOptions | undefined][] = []
  let now = 0
  const open = appOpener(
    () => ({ activeSessionId, openCenterTab: (tab, options) => void opened.push([tab, options]) }),
    () => now
  )
  return { open, opened, advance: (ms: number) => void (now += ms) }
}

test.each([
  ["the session the page shows brings the app to the front", SESSION, true],
  ["another session opens it beside the others", OTHER_SESSION, false],
])("apps.open from %s", (_, session, focus) => {
  const { open, opened } = opener(SESSION)
  open(APP, session)
  expect(opened).toEqual([[{ kind: "app", app: APP }, { focus }]])
})

test("an app opened just now is not opened again until a while later", () => {
  const { open, opened, advance } = opener(SESSION)
  open(APP, SESSION)
  open(APP, SESSION)
  open(OTHER_APP, SESSION)
  advance(APP_OPEN_QUIET_MS)
  open(APP, SESSION)
  expect(opened.map(([tab]) => tab)).toEqual([
    { kind: "app", app: APP },
    { kind: "app", app: OTHER_APP },
    { kind: "app", app: APP },
  ])
})

const USERS = [{ session_id: SESSION, last_used_ms: 1, via: "publish" as const }]

test.each([
  ["keeps what it read when a later read fails", [Response.json(USERS), new Response("down", { status: 500 })], USERS],
  ["reads again what moved", [Response.json([]), Response.json(USERS)], USERS],
])("reading the sessions that used an app %s", async (_, answers, expected) => {
  const pending = [...answers]
  const app = createAppStore({
    page: TEST_PAGE,
    fetch: (input) => (String(input).endsWith(`/${APP}/sessions`) ? Promise.resolve(pending.shift()!) : new Promise(() => undefined)),
    storage,
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })

  await app.getState().readAppSessionUsers(APP)
  await app.getState().readAppSessionUsers(APP)

  expect(app.getState().appSessionUsers).toEqual({ [APP]: expected })
})

test("an earlier read of an app's users answering last leaves the later one's", async () => {
  const answers: ((response: Response) => void)[] = []
  const app = createAppStore({
    page: TEST_PAGE,
    fetch: (input) => (String(input).endsWith(`/${APP}/sessions`) ? new Promise((resolve) => answers.push(resolve)) : new Promise(() => undefined)),
    storage,
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })

  const earlier = app.getState().readAppSessionUsers(APP)
  const later = app.getState().readAppSessionUsers(APP)
  await settle()
  answers[1]!(Response.json(USERS))
  await later
  answers[0]!(Response.json([]))
  await earlier

  expect(app.getState().appSessionUsers).toEqual({ [APP]: USERS })
})
