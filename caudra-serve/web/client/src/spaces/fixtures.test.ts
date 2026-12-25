import { expect, test } from "bun:test"

import type { Refused } from "@/lib/api"
import { refusedField, spacesClient, type SpaceEdit, type SpacesClient } from "@/spaces/api"
import choices from "./fixtures/choices.json"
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
  ["written", written, (client) => client.write(EDIT, AT)],
  ["preview", preview, (client) => client.write(EDIT, AT)],
])("the client keeps all of the server's answer in %s.json", async (_, answer, read) => {
  expect(await read(answering(answer))).toEqual(answer)
})

test("the client finds the field of the value that the server refused", async () => {
  const field = await answering(refused, INVALID).write(EDIT, AT).catch((error: Refused) => refusedField(error))
  expect(field).toBe(refused.field)
})
