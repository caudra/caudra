import { expect, test } from "bun:test"

import { parseEvents, SNAPSHOT_EVENT, SPACES_EVENT } from "@/events/stream"
import type { Refused } from "@/lib/api"
import { ALL_SPACES, GENERAL, refusedField, spacesClient, type SpaceEdit, type SpacesClient } from "@/spaces/api"
import { countsBySpace, startSpace } from "@/spaces/model"
import activity from "./fixtures/activity.json"
import choices from "./fixtures/choices.json"
import events from "./fixtures/events.json"
import history from "./fixtures/history.json"
import items from "./fixtures/items.json"
import preview from "./fixtures/preview.json"
import refused from "./fixtures/refused.json"
import spaces from "./fixtures/spaces.json"
import written from "./fixtures/written.json"

const INVALID = 422
const EDIT: SpaceEdit = { kind: "undo", change: 1 }
const AT = { revision: 1, preview: false }
const storage = { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} }

/** The client of a server that answers every request with `body`. */
const answering = (body: unknown, status?: number) => spacesClient(() => Promise.resolve(Response.json(body, { status })), storage)

test.each<[string, unknown, (client: SpacesClient) => Promise<unknown>]>([
  ["spaces", spaces, (client) => client.spaces()],
  ["items", items, (client) => client.items()],
  ["history", history, (client) => client.history(null, null)],
  ["choices", choices, (client) => client.choices()],
  ["activity", activity, (client) => client.activity(GENERAL)],
  ["written", written, (client) => client.write(EDIT, AT)],
  ["preview", preview, (client) => client.write(EDIT, AT)],
])("the client keeps all of the server's answer in %s.json", async (_, answer, read) => {
  expect(await read(answering(answer))).toEqual(answer)
})

test("the client finds the field of the value that the server refused", async () => {
  const field = await answering(refused, INVALID).write(EDIT, AT).catch((error: Refused) => refusedField(error))
  expect(field).toBe(refused.field)
})

test("the client finds the spaces of sessions and projects in events.json", async () => {
  const text = Object.entries(events).map(([name, data]) => `event: ${name}\ndata: ${JSON.stringify(data)}\n\n`)
  const told = parseEvents(text.join("")).events
  expect(told).toContainEqual({ kind: SPACES_EVENT, revision: events.spaces.revision })

  const project = events.projects.tree[0]!
  expect(items.items.map(({ item }) => item)).toContain(project.project_id)
  const [home, sharing] = project.spaces as [string, string]
  expect(project.spaces.map((space) => startSpace(space, project))).toEqual([home, sharing])
  expect(startSpace(GENERAL, project)).toBeNull()

  const sessions = told.flatMap((event) => (event.kind === SNAPSHOT_EVENT ? event.sessions : []))
  const statuses = Object.fromEntries(sessions.map((status) => [status.session, status]))
  const counts = countsBySpace(await answering(spaces).spaces(), { statuses, sessions: {}, unseenSessions: {} })
  const running = Object.fromEntries(Object.entries(counts).map(([space, count]) => [space, count.running]))
  expect(running).toEqual({ [ALL_SPACES]: 2, [GENERAL]: 1, [home]: 1, [sharing]: 0 })
})
