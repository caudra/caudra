import { expect, test } from "bun:test"

import { appPath, appsApi, NoApp, RevisionChanged, RollbackConfirmNeeded, type AppSessionUser } from "@/apps/api"
import { ACTIVE_REVISION, APP, DAILY, detail, OLDER_REVISION, run, RUN_ID } from "@/apps/fixture"
import { Refused } from "@/lib/api"
import type { TokenStorage } from "@/store"

const storage: TokenStorage = { getItem: () => null, setItem: () => {}, removeItem: () => {} }
const CONFLICT = 409
const FORBIDDEN = 403
const NOT_FOUND = 404
const NO_CONTENT = 204
const DENIED = "A rule of yours denies apps.rollback for standup."
const NO_APP = "No installed app has this name.\n"
const CONTEXT = "+ http https://wider.example.com"
const OCCURRENCE_CURSOR = "1700000000000.7"

interface Sent {
  path: string
  method: string
  body: unknown
}

/** An api whose server answers every request with `answer`, and the requests it sent. */
function api(answer: (path: string) => Response) {
  const sent: Sent[] = []
  const client = appsApi(async (requested, init) => {
    const path = String(requested)
    sent.push({ path, method: init?.method ?? "GET", body: init?.body ? (JSON.parse(String(init.body)) as unknown) : null })
    return answer(path)
  }, storage)
  return { client, sent }
}

test("reads an app's detail as the server writes it", async () => {
  const { client } = api(() => Response.json(detail()))
  expect(await client.detail(APP)).toEqual(detail())
})

test("an app the server lacks is NoApp", async () => {
  const { client } = api(() => new Response(NO_APP, { status: NOT_FOUND }))
  await expect(client.detail(APP)).rejects.toBeInstanceOf(NoApp)
})

test("pages runs and occurrences from the cursor it is given", async () => {
  const { client, sent } = api((path) => (path.includes("/runs") ? Response.json({ runs: [run()], next: "aprun_x" }) : Response.json({ occurrences: [], next: null })))
  expect(await client.runs(APP, "aprun_y")).toEqual({ items: [run()], next: "aprun_x" })
  expect(await client.occurrences(APP, DAILY, OCCURRENCE_CURSOR)).toEqual({ items: [], next: null })
  expect(sent.map((request) => request.path)).toEqual([`${appPath(APP)}/runs?before=aprun_y`, `${appPath(APP)}/triggers/${DAILY}/occurrences?before=${OCCURRENCE_CURSOR}`])
})

const SESSION_USERS: AppSessionUser[] = [
  { session_id: "s-publisher", last_used_ms: 2, via: "publish" },
  { session_id: "s-caller", last_used_ms: 1, via: "run" },
]

test("reads the sessions that used an app in the order the server lists them", async () => {
  const { client, sent } = api(() => Response.json(SESSION_USERS))
  expect(await client.sessionUsers(APP)).toEqual(SESSION_USERS)
  expect(sent.map((request) => request.path)).toEqual([`${appPath(APP)}/sessions`])
})

test.each([
  ["an unknown use", [{ ...SESSION_USERS[0], via: "edit" }]],
  ["no session", [{ last_used_ms: 1, via: "run" }]],
  ["no list", { sessions: SESSION_USERS }],
])("a list of session users with %s is refused", async (_, answer) => {
  const { client } = api(() => Response.json(answer))
  await expect(client.sessionUsers(APP)).rejects.toThrow()
})

test("dismissing a run posts to the run's dismiss route", async () => {
  const { client, sent } = api(() => new Response(null, { status: NO_CONTENT }))
  await client.dismissRun(APP, RUN_ID)
  expect(sent).toEqual([{ path: `${appPath(APP)}/runs/${RUN_ID}/dismiss`, method: "POST", body: null }])
})

test.each([
  [true, DAILY, `${appPath(APP)}/triggers/${DAILY}/pause`],
  [false, DAILY, `${appPath(APP)}/triggers/${DAILY}/resume`],
  [true, undefined, `${appPath(APP)}/triggers/pause`],
  [false, undefined, `${appPath(APP)}/triggers/resume`],
])("pausing %p for trigger %p posts to %s", async (paused, trigger, path) => {
  const { client, sent } = api(() => Response.json({ paused: 1 }))
  await client.setPaused(APP, paused, trigger)
  expect(sent).toEqual([{ path, method: "POST", body: null }])
})

test("a rollback that reaches more asks with what it widens", async () => {
  const asked = { reason: "confirm", revision: OLDER_REVISION, active: ACTIVE_REVISION, context: CONTEXT, connections: [], approval: "ap1" }
  const { client, sent } = api(() => Response.json(asked, { status: CONFLICT }))
  const refusal = await client.rollback(APP, { revision: OLDER_REVISION, expected: ACTIVE_REVISION }).catch((error: unknown) => error)
  expect(refusal).toBeInstanceOf(RollbackConfirmNeeded)
  expect((refusal as RollbackConfirmNeeded).request).toEqual({ revision: OLDER_REVISION, active: ACTIVE_REVISION, context: CONTEXT, connections: [], approval: "ap1" })
  expect(sent[0]!.body).toEqual({ revision: OLDER_REVISION, expected: ACTIVE_REVISION })
})

test.each([
  ["revision_changed", Response.json({ reason: "revision_changed", revision: OLDER_REVISION }, { status: CONFLICT }), RevisionChanged],
  ["denied", Response.json({ reason: "denied", message: DENIED }, { status: FORBIDDEN }), Refused],
])("a rollback refused as %s throws what the page tells the user", async (_, answer, kind) => {
  const { client } = api(() => answer)
  const refusal = await client.rollback(APP, { revision: OLDER_REVISION, expected: ACTIVE_REVISION }).catch((error: unknown) => error)
  expect(refusal).toBeInstanceOf(kind)
  if (refusal instanceof Refused) expect(refusal.message).toBe(DENIED)
})

test("uninstalls against the revision the page shows", async () => {
  const { client, sent } = api(() => new Response(null, { status: NO_CONTENT }))
  await client.uninstall(APP, ACTIVE_REVISION)
  expect(sent).toEqual([{ path: `${appPath(APP)}?revision=${ACTIVE_REVISION}`, method: "DELETE", body: null }])
})
