import { afterEach, expect, jest, test } from "bun:test"

import { serverSummary, serverVersion } from "@/lib/server-status"
import {
  createAppStore,
  DEVICE_TOKEN,
  INFO_PATH,
  LOGIN_PATH,
  POLL_INTERVAL_MS,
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
const QUIET_POLLS = 5
const OK = 200

function server() {
  const state = { up: true, status: OK, infoRequests: 0 }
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
    expect(path).toBe(INFO_PATH)
    state.infoRequests++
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

/** Lets a poll a timer started finish: fake timers leave immediates alone. */
function settled(): Promise<void> {
  return new Promise((resolve) => setImmediate(resolve))
}

afterEach(() => {
  jest.useRealTimers()
})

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

test("a poll that signs the browser out drops an earlier refusal", async () => {
  const { state, fetch } = server()
  const store = createShellStore(fetch, storage(TOKEN))
  await store.getState().connect(USED_CODE)
  expect(store.getState()).toMatchObject({ connection: "online", refusal: REFUSED })

  state.status = UNAUTHORIZED
  await store.getState().refresh()

  expect(store.getState()).toMatchObject({ connection: "signed-out", refusal: null })
})

test("polling stops on a 401, resumes after a link, and ends on unwatch", async () => {
  jest.useFakeTimers()
  const { state, fetch } = server()
  const store = createShellStore(fetch, storage(TOKEN))
  await store.getState().connect(null)
  const unwatch = store.getState().watch()
  async function polls(count: number): Promise<number> {
    const before = state.infoRequests
    for (let interval = 0; interval < count; interval++) {
      jest.advanceTimersByTime(POLL_INTERVAL_MS)
      await settled()
    }
    return state.infoRequests - before
  }

  expect(await polls(1)).toBe(1)
  state.status = UNAUTHORIZED
  expect(await polls(1)).toBe(1)
  expect(store.getState().connection).toBe("signed-out")
  expect(await polls(QUIET_POLLS)).toBe(0)

  state.status = OK
  await store.getState().connect(FRESH_CODE)
  expect(await polls(QUIET_POLLS)).toBe(QUIET_POLLS)
  expect(store.getState().connection).toBe("online")

  unwatch()
  expect(await polls(QUIET_POLLS)).toBe(0)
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
