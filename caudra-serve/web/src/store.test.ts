import { expect, test } from "bun:test"

import { EVENTS_PATH } from "@/events/stream"
import { CONNECTION_NOTES } from "@/connection/diagnosis"
import { isSignedIn, serverSummary, serverVersion } from "#web/lib/server-status"
import {
  createAppStore,
  type Connection,
  DEVICE_TOKEN,
  INFO_PATH,
  LOGIN_PATH,
  UNAUTHORIZED,
  type Fetch,
  type ServerInfo,
  type TokenStorage,
} from "@/store"

const INFO: ServerInfo = {
  version: "0.2.0",
  pid: 42,
  started_at: "2026-10-23T00:00:00Z",
  ephemeral: false,
}
const TOKEN = "device-token"
const OFFLINE = "connection refused"
const USED_CODE = "used-code"
const FRESH_CODE = "fresh-code"
const REFUSED = "This sign-in link was used already or has expired."
const FORBIDDEN = 403
const OK = 200

function server() {
  const state = { up: true, status: OK }
  const fetch: Fetch = async (path, init) => {
    if (!state.up) {
      throw new TypeError(OFFLINE)
    }
    if (path === LOGIN_PATH) {
      const { code } = JSON.parse(String(init?.body)) as { code: string }
      return code === FRESH_CODE
        ? Response.json({ token: TOKEN })
        : new Response(REFUSED, { status: FORBIDDEN })
    }
    if (path === EVENTS_PATH) {
      return new Promise<Response>(() => undefined)
    }
    expect(path).toBe(INFO_PATH)
    return Response.json(INFO, { status: state.status })
  }
  return { state, fetch }
}

/** The shell alone: no session is open, so the chat never connects. */
function createShellStore(fetch: Fetch, storage: TokenStorage) {
  return createAppStore({
    fetch,
    storage,
    openSocket: () => Promise.reject(new Error("no socket in a shell test")),
    route: { read: () => null, write: () => {} },
    schedule: (flush) => flush(),
    newPromptId: () => "",
    setTimeout: () => () => undefined,
  })
}

function storage(token: string | null) {
  const items = new Map(token === null ? [] : [[DEVICE_TOKEN, token]])
  return {
    getItem: (key: string) => items.get(key) ?? null,
    setItem: (key: string, value: string) => void items.set(key, value),
    removeItem: (key: string) => void items.delete(key),
  }
}

test("the connection follows the server down and back up", async () => {
  const { state, fetch } = server()
  const store = createShellStore(fetch, storage(TOKEN))

  await store.getState().connect(null)
  expect(store.getState()).toMatchObject({ connection: "online", info: INFO })

  state.up = false
  await store.getState().refresh()
  expect(store.getState().connection).toBe("unreachable")

  state.up = true
  await store.getState().refresh()
  expect(store.getState()).toMatchObject({ connection: "online", info: INFO })
})

test("an unreachable server is only last seen, never running", async () => {
  const { state, fetch } = server()
  const store = createShellStore(fetch, storage(TOKEN))
  await store.getState().connect(null)
  expect(serverSummary(store.getState())).toBe(
    `Caudra ${INFO.version} is running as process ${INFO.pid}.`
  )

  state.up = false
  await store.getState().refresh()

  expect(serverSummary(store.getState())).toBe(
    `Last seen: Caudra ${INFO.version}, process ${INFO.pid}.`
  )
  expect(serverVersion(store.getState())).toBe(`Last seen: server ${INFO.version}`)
})

test.each<[Connection, ServerInfo | null, boolean]>([
  ["online", INFO, true],
  ["unreachable", INFO, true],
  ["unreachable", null, false],
  ["connecting", null, false],
  ["signed-out", null, false],
])("a page %s with the server last seen as %o shows what it gave: %p", (connection, info, shown) => {
  expect(isSignedIn({ connection, info })).toBe(shown)
})

test("a refused link opened while signed out stays shown", async () => {
  const { state, fetch } = server()
  const store = createShellStore(fetch, storage(null))
  state.status = UNAUTHORIZED

  await store.getState().connect(USED_CODE)

  expect(store.getState()).toMatchObject({
    connection: "signed-out",
    refusal: REFUSED,
  })
})

test("pairing keeps the login's Origin refusal when the unsigned info request returns 401", async () => {
  const store = createShellStore(async (path) => path === LOGIN_PATH
    ? new Response("Only a page this server served, or one [serve] allowed_origins lists, may do this\n", { status: FORBIDDEN })
    : new Response(null, { status: UNAUTHORIZED }), storage(null))
  await store.getState().connect(FRESH_CODE)
  expect(store.getState()).toMatchObject({ connection: "signed-out", refusal: CONNECTION_NOTES.origin })
})

test("pairing reports a TLS failure and clears it when the server answers", async () => {
  let ready = false
  const store = createShellStore(async () => {
    if (!ready) throw new Error("self-signed certificate")
    return Response.json(INFO)
  }, storage(null))
  await store.getState().connect(FRESH_CODE)
  expect(store.getState()).toMatchObject({ connection: "unreachable", connectionFailure: "tls" })
  ready = true
  await store.getState().refresh()
  expect(store.getState()).toMatchObject({ connection: "online", connectionFailure: null })
})

test("a check that signs the browser out drops an earlier refusal", async () => {
  const { state, fetch } = server()
  const store = createShellStore(fetch, storage(TOKEN))
  await store.getState().connect(USED_CODE)
  expect(store.getState()).toMatchObject({ connection: "online", refusal: REFUSED })

  state.status = UNAUTHORIZED
  await store.getState().refresh()

  expect(store.getState()).toMatchObject({ connection: "signed-out", refusal: null })
})

test("a refused token signs the browser out and is forgotten", async () => {
  const { state, fetch } = server()
  const tokens = storage(TOKEN)
  const store = createShellStore(fetch, tokens)
  state.status = UNAUTHORIZED

  await store.getState().connect(null)

  expect(store.getState()).toMatchObject({ connection: "signed-out", info: null })
  expect(tokens.getItem(DEVICE_TOKEN)).toBeNull()
})
