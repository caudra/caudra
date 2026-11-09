import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import {
  DEVICES_PATH,
  devicePath,
  INSUFFICIENT_STORAGE,
  INTERNAL_SERVER_ERROR,
  type Device,
  type NotSaved,
} from "@/devices/api"
import {
  DeviceList,
  NO_DEVICES,
  NOT_SAVED,
  RECENT,
  UNSAVED_SIGN_OUTS,
  formatTime,
  lastUsed,
} from "@/devices/devices-panel"
import { EVENTS_PATH } from "@/events/stream"
import { createAppStore, DEVICE_TOKEN, INFO_PATH, StoreContext, UNAUTHORIZED, type AppStore } from "@/store"

const TOKEN = "this-browser"
const THIS: Device = {
  id: "this",
  label: "Firefox on Linux",
  created_at: "2026-10-01T10:00:00Z",
  last_seen: "2026-10-25T10:00:00Z",
  expires_at: "2026-11-24T10:00:00Z",
  current: true,
  unsaved_sign_out: null,
}
const PHONE: Device = { ...THIS, id: "phone", label: "Safari on iPhone", current: false }
const REFUSED = "Only the command line may do this"
const UNTIL_RESTART = "Signed out until the server restarts: Caudra couldn't save this."
const LIST_REMOVED = "Signed out, but the server could not save that."
const DEVICE_ROW = '[data-testid="device-row"]'
const THIS_DEVICE = '[data-testid="this-device"]'
const DEVICES_ERROR = '[data-testid="devices-error"]'
const DEVICES_WARNING = '[data-testid="devices-warning"]'
const DEVICE_EXPIRES = '[data-testid="device-expires"]'
const UNSAVED_SIGN_OUT = '[data-testid="unsaved-sign-out"]'
const RETRY = '[data-testid="retry-sign-out"]'
const SIGN_OUT = '[data-testid="sign-out-device"]'
const NO_CONTENT = 204
const FORBIDDEN = 403
const MINUTE_MS = 60 * 1000
const DAY_MS = 24 * 60 * MINUTE_MS

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) {
    act(() => root.unmount())
  }
  document.body.replaceChildren()
})

interface Refusal {
  status: number
  body: string
  /** Set for a sign-out the server took but could not save. */
  notSaved?: NotSaved
}

const FORBIDDEN_CHANGE: Refusal = { status: FORBIDDEN, body: REFUSED }
const NOT_SAVED_CHANGE: Refusal = { status: INSUFFICIENT_STORAGE, body: UNTIL_RESTART, notSaved: "file_kept" }
const LIST_REMOVED_CHANGE: Refusal = { status: INTERNAL_SERVER_ERROR, body: LIST_REMOVED, notSaved: "file_removed" }

/** A server that keeps `devices` signed in, answers each change with
 * `refusal` while one is set, and what each request asked. As the server
 * does, a sign-out it cannot save still signs out, and stays listed until a
 * save, which saves every one of them. */
function fakeServer(devices: Device[], refusal: Refusal | null = null) {
  const signedIn = new Map(devices.map((device) => [device.id, device]))
  const unsaved = new Map<string, Device>()
  const signOff = (signedOff: Device[]) => {
    for (const device of signedOff) {
      signedIn.delete(device.id)
    }
    const notSaved = server.refusal?.notSaved
    if (server.refusal && notSaved) {
      for (const device of [...unsaved.values(), ...signedOff]) {
        unsaved.set(device.id, { ...device, current: false, unsaved_sign_out: notSaved })
      }
      return new Response(server.refusal.body, { status: server.refusal.status })
    }
    unsaved.clear()
    return new Response(null, { status: NO_CONTENT })
  }
  const asked: string[] = []
  const tokens = new Map<string, string>()
  tokens.set(TOKEN, THIS.id)
  const fetch = async (path: string, init?: RequestInit) => {
    const method = init?.method ?? "GET"
    asked.push(`${method} ${path}`)
    const bearer = new Headers(init?.headers).get("Authorization")?.replace("Bearer ", "")
    const holder = bearer === undefined ? undefined : tokens.get(bearer)
    if (holder === undefined || !signedIn.has(holder)) {
      return new Response(null, { status: UNAUTHORIZED })
    }
    if (method !== "GET" && server.refusal && !server.refusal.notSaved) {
      return new Response(server.refusal.body, { status: server.refusal.status })
    }
    if (path === EVENTS_PATH) {
      return new Promise<Response>(() => undefined)
    }
    if (path === INFO_PATH) {
      return Response.json({ version: "0.2.0", pid: 1, started_at: THIS.created_at, ephemeral: false })
    }
    if (path === DEVICES_PATH && method === "GET") {
      const current = (device: Device) => ({ ...device, current: device.id === holder })
      return Response.json([...unsaved.values(), ...[...signedIn.values()].map(current)])
    }
    if (path === DEVICES_PATH && method === "DELETE") {
      return signOff([...signedIn.values()])
    }
    const device = [...signedIn.values(), ...unsaved.values()].find((device) => path === devicePath(device.id))
    if (device !== undefined && method === "DELETE") {
      return signOff(signedIn.has(device.id) ? [device] : [])
    }
    return new Response(null, { status: 404 })
  }
  const server = { fetch, asked, refusal }
  return server
}

function signedInStore(fetch: (path: string, init?: RequestInit) => Promise<Response>): {
  store: AppStore
  stored: Map<string, string>
} {
  const stored = new Map([[DEVICE_TOKEN, TOKEN]])
  const store = createAppStore({
    fetch,
    storage: {
      getItem: (key) => stored.get(key) ?? null,
      setItem: (key, value) => void stored.set(key, value),
      removeItem: (key) => void stored.delete(key),
    },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.setState({ connection: "online" })
  return { store, stored }
}

function mountList(store: AppStore): HTMLElement {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() =>
    root.render(
      <StoreContext.Provider value={store}>
        <DeviceList />
      </StoreContext.Provider>
    )
  )
  return container
}

test("the list marks this browser and only this one", async () => {
  const { fetch } = fakeServer([THIS, PHONE])
  const { store } = signedInStore(fetch)
  const container = mountList(store)

  await act(() => store.getState().refreshDevices())

  const rows = [...container.querySelectorAll(DEVICE_ROW)]
  expect(rows.map((row) => row.getAttribute("data-device-id"))).toEqual([THIS.id, PHONE.id])
  expect(rows.map((row) => row.querySelector(THIS_DEVICE) !== null)).toEqual([true, false])
  expect(container.textContent).toContain(PHONE.label)
  expect(rows[0].querySelector(DEVICE_EXPIRES)?.textContent).toBe(`Expires ${formatTime(THIS.expires_at)}`)
})

test("an empty list says no browser is signed in", async () => {
  const { store } = signedInStore(fakeServer([THIS]).fetch)
  const container = mountList(store)

  act(() => store.setState({ devices: [] }))

  expect(container.textContent).toContain(NO_DEVICES)
})

test("signing out another browser lists again and keeps this one signed in", async () => {
  const { fetch, asked } = fakeServer([THIS, PHONE])
  const { store, stored } = signedInStore(fetch)
  await store.getState().refreshDevices()

  await store.getState().signOutDevice(PHONE.id)

  expect(asked).toContain(`DELETE ${devicePath(PHONE.id)}`)
  expect(store.getState().devices).toEqual([THIS])
  expect(store.getState().connection).toBe("online")
  expect(stored.get(DEVICE_TOKEN)).toBe(TOKEN)
})

test("signing out this browser signs it out of the page", async () => {
  const { fetch } = fakeServer([THIS, PHONE])
  const { store, stored } = signedInStore(fetch)
  await store.getState().refreshDevices()

  await store.getState().signOutDevice(THIS.id)

  expect(store.getState().connection).toBe("signed-out")
  expect(store.getState().devices).toBeNull()
  expect(stored.has(DEVICE_TOKEN)).toBe(false)
})

test("signing out every browser signs this one out too", async () => {
  const { fetch, asked } = fakeServer([THIS, PHONE])
  const { store, stored } = signedInStore(fetch)

  await store.getState().signOutEveryDevice()

  expect(asked).toContain(`DELETE ${DEVICES_PATH}`)
  expect(store.getState().connection).toBe("signed-out")
  expect(stored.has(DEVICE_TOKEN)).toBe(false)
})

test("a refused sign-out shows why and signs nobody out", async () => {
  const { fetch } = fakeServer([THIS, PHONE], FORBIDDEN_CHANGE)
  const { store } = signedInStore(fetch)
  const container = mountList(store)
  await act(() => store.getState().refreshDevices())

  await act(() => store.getState().signOutEveryDevice())

  expect(container.querySelector(DEVICES_ERROR)?.textContent).toBe(REFUSED)
  expect(store.getState().connection).toBe("online")
  expect(store.getState().devices).toEqual([THIS, PHONE])
})

test.each([
  ["kept its list", NOT_SAVED_CHANGE],
  ["removed its list", LIST_REMOVED_CHANGE],
])("a sign-out the server could not save and %s stays listed to retry with what a restart does, after a reopen too, until a save", async (_, change) => {
  const server = fakeServer([THIS, PHONE], change)
  const { store } = signedInStore(server.fetch)
  const container = mountList(store)
  await act(() => store.getState().refreshDevices())

  await act(() => store.getState().signOutDevice(PHONE.id))
  const reopened = signedInStore(server.fetch).store
  const again = mountList(reopened)
  await act(() => reopened.getState().refreshDevices())

  for (const shown of [container, again]) {
    const phone = shown.querySelector(`${DEVICE_ROW}[data-device-id="${PHONE.id}"]`)
    expect(phone?.querySelector(UNSAVED_SIGN_OUT)?.textContent).toBe(NOT_SAVED)
    expect(phone?.querySelector(RETRY)).not.toBeNull()
    expect(phone?.querySelector(SIGN_OUT)).toBeNull()
    expect(shown.querySelector(DEVICES_WARNING)?.textContent).toBe(UNSAVED_SIGN_OUTS[change.notSaved!])
    expect(shown.querySelector(DEVICES_ERROR)).toBeNull()
  }

  server.refusal = null
  await act(async () => (again.querySelector(RETRY) as HTMLButtonElement).click())
  await act(() => reopened.getState().refreshDevices())

  expect(server.asked.filter((asked) => asked === `DELETE ${devicePath(PHONE.id)}`)).toHaveLength(2)
  expect(again.querySelector(DEVICES_WARNING)).toBeNull()
  expect(reopened.getState().devices?.map((device) => device.id)).toEqual([THIS.id])
})

test.each([
  ["this browser", (store: AppStore) => store.getState().signOutDevice(THIS.id), NOT_SAVED_CHANGE],
  ["every browser", (store: AppStore) => store.getState().signOutEveryDevice(), NOT_SAVED_CHANGE],
  ["this browser", (store: AppStore) => store.getState().signOutDevice(THIS.id), LIST_REMOVED_CHANGE],
  ["every browser", (store: AppStore) => store.getState().signOutEveryDevice(), LIST_REMOVED_CHANGE],
])("signing out %s unsaved shows the sign-in, since this browser is signed out all the same", async (_, signOut, change) => {
  const { fetch } = fakeServer([THIS, PHONE], change)
  const { store, stored } = signedInStore(fetch)
  await store.getState().refreshDevices()

  await signOut(store)

  expect(store.getState().connection).toBe("signed-out")
  expect(store.getState().devicesError).toBeNull()
  expect(stored.has(DEVICE_TOKEN)).toBe(false)
})

test.each([
  [MINUTE_MS, true],
  [DAY_MS, false],
])("a browser used %d ms ago shows as used in the last hour: %p", (ago, recent) => {
  const now = Date.parse(THIS.last_seen) + ago

  expect(lastUsed(THIS.last_seen, now) === RECENT).toBe(recent)
})
