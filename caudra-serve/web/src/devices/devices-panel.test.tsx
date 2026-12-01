import { afterEach, expect, jest, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import {
  DEVICE_INVITATIONS_PATH,
  DEVICES_PATH,
  devicePath,
  INSUFFICIENT_STORAGE,
  INTERNAL_SERVER_ERROR,
  invitationPath,
  type Device,
  type DevicePairing,
  type NotSaved,
  type PairingOutcome,
} from "@/devices/api"
import { DeviceList, NO_DEVICES } from "#web/devices/devices-panel"
import { formatTime, lastUsed, NOT_SAVED, pushText, RECENT, UNSAVED_SIGN_OUTS } from "@/devices/text"
import {
  LINK_CANCELLED,
  LINK_EXPIRED,
  LINK_SECRET,
  PairDeviceDialog,
  signedInText,
} from "#web/devices/pair-device-dialog"
import { EVENTS_PATH } from "@/events/stream"
import { CONNECT_INTERFACE, PAIR_INTERFACE_KEY } from "@/lib/pair-interface"
import { lastRouteLabel, routeDetail, type Route } from "@/lib/route"
import { createAppStore, DEVICE_TOKEN, INFO_PATH, StoreContext, UNAUTHORIZED, type AppStore } from "@/store"
import { Routed } from "#web/test/router"

const TOKEN = "this-browser"
const THIS: Device = {
  id: "this",
  label: "Firefox on Linux",
  created_at: "2026-10-01T10:00:00Z",
  last_seen: "2026-10-25T10:00:00Z",
  expires_at: "2026-11-24T10:00:00Z",
  current: true,
  unsaved_sign_out: null,
  push: null,
}
const PHONE: Device = { ...THIS, id: "phone", label: "Caudra app on Android", current: false, push: "ntfy.sh" }
const SINCE = Date.UTC(2026, 9, 25, 10)
const LAN_TCP: Route = { path: "lan", transport: "tcp", protocol: "http/1.1", since: SINCE }
const RELAY_QUIC: Route = { path: "relay", transport: "quic", protocol: "h3", since: SINCE }
const DEVICE_ROUTES = '[data-testid="device-routes"]'
const DEVICE_LAST_ROUTE = '[data-testid="device-last-route"]'
const DEVICE_CONNECTIONS = '[data-testid="device-connections"]'
const REFUSED = "Only the command line may do this"
const UNTIL_RESTART = "Signed out until the server restarts: Caudra couldn't save this."
const LIST_REMOVED = "Signed out, but the server could not save that."
const DEVICE_ROW = '[data-testid="device-row"]'
const THIS_DEVICE = '[data-testid="this-device"]'
const DEVICES_ERROR = '[data-testid="devices-error"]'
const DEVICES_WARNING = '[data-testid="devices-warning"]'
const DEVICE_EXPIRES = '[data-testid="device-expires"]'
const DEVICE_PUSH = '[data-testid="device-push"]'
const DEVICE_DETAILS = '[data-testid="device-details"]'
const UNSAVED_SIGN_OUT = '[data-testid="unsaved-sign-out"]'
const RETRY = '[data-testid="retry-sign-out"]'
const SIGN_OUT = '[data-testid="sign-out-device"]'
const NO_CONTENT = 204
const FORBIDDEN = 403
const SECOND_MS = 1000
const MINUTE_MS = 60 * SECOND_MS
const CODE_LIFETIME_MS = 5 * MINUTE_MS
const QR = { size: 21, path: "M0 0h7v1h-7z" }
const OTHER_QR = { size: 21, path: "M1 0h6v1h-6z" }
const LOOPBACK_QR = { size: 21, path: "M2 0h5v1h-5z" }
const TAILSCALE_LINK = {
  interface: "tailscale0",
  address: "[fd7a:115c:a1e0::2]:22837",
  url: "http://[fd7a:115c:a1e0::2]:22837/#code=Vb2",
  qr: QR,
}
const LAN_LINK = { interface: "wlan0", address: "192.168.1.20:22837", url: "http://192.168.1.20:22837/#code=Vb2", qr: OTHER_QR }
const LOOPBACK_LINK = { interface: "lo", address: "127.0.0.1:22837", url: "http://127.0.0.1:22837/#code=Vb2", qr: LOOPBACK_QR }
const PAIR_LINKS = [TAILSCALE_LINK, LAN_LINK, LOOPBACK_LINK]
const CONNECT_LINK = { interface: CONNECT_INTERFACE, address: "device.example.test:443", url: "https://device.example.test/#code=Vb2", qr: QR }
const CONNECT_WAITING = "caudra connect waits for its certificate. The other links work now."
const LOOPBACK_ONLY =
  "The Caudra server listens on loopback only, so no other device can reach it. Restart it on an address other devices reach."
const NO_CODE = "The server could not mint a sign-in code; see the server's log"
const PAIR_DEVICE = '[data-testid="pair-device"]'
const PAIR_LINK = '[data-testid="pair-link"]'
const PAIR_EXPIRY = '[data-testid="pair-link-expiry"]'
const PAIR_INTERFACE = '[data-testid="pair-interface"]'
const PAIR_SIGNED_IN = '[data-testid="pair-signed-in"]'
const PAIRING = "p".repeat(43)
const PHONE_ADDRESS = "192.168.1.30:51000"
const DAY_MS = 24 * 60 * MINUTE_MS

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  jest.useRealTimers()
  localStorage.clear()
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
function fakeServer(devices: Device[], refusal: Refusal | null = null, links = PAIR_LINKS, advice?: string, connect_waiting?: string) {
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
    if (path === DEVICE_INVITATIONS_PATH && method === "POST") {
      const pairing: DevicePairing = {
        links,
        expires_at: Date.now() + CODE_LIFETIME_MS,
        advice,
        connect_waiting,
        pairing: server.pairing,
      }
      return Response.json(pairing)
    }
    if (server.pairing !== undefined && path === invitationPath(server.pairing) && method === "GET") {
      server.watches.push(init?.signal ?? null)
      return new Promise<Response>((resolve) => server.outcomes.push((outcome) => resolve(Response.json(outcome))))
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
  const server = {
    fetch,
    asked,
    refusal,
    /** The pairing id each minted code reports, or none, as an older server. */
    pairing: undefined as string | undefined,
    /** Answers the oldest unanswered ask of what became of the code. */
    outcomes: [] as ((outcome: PairingOutcome) => void)[],
    watches: [] as (AbortSignal | null)[],
  }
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

function mount(store: AppStore, element: ReactNode): HTMLElement {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(<StoreContext.Provider value={store}><Routed>{element}</Routed></StoreContext.Provider>))
  return container
}

function mountList(store: AppStore): HTMLElement {
  return mount(store, <DeviceList />)
}

async function click(element: Element | null) {
  await act(async () => (element as HTMLElement).click())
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
  expect(rows.map((row) => row.querySelector(DEVICE_PUSH)?.getAttribute("aria-label") ?? null)).toEqual([null, pushText(PHONE.push!)])
  expect(rows.map((row) => row.querySelector(DEVICE_EXPIRES))).toEqual([null, null])
})

test.each([
  [THIS, "Off"],
  [PHONE, pushText(PHONE.push!)],
])("a browser's details show when it expires and how it gets notifications", async (device, notifications) => {
  const { fetch } = fakeServer([THIS, PHONE])
  const { store } = signedInStore(fetch)
  const container = mountList(store)
  await act(() => store.getState().refreshDevices())

  const row = container.querySelector(`${DEVICE_ROW}[data-device-id="${device.id}"]`)!
  await click([...row.querySelectorAll("button")].find((button) => button.textContent === device.label)!)

  expect(document.querySelector(`${DEVICE_DETAILS} ${DEVICE_EXPIRES}`)?.textContent).toBe(formatTime(device.expires_at))
  expect(document.querySelector(`${DEVICE_DETAILS} [data-testid="device-notifications"]`)?.textContent).toBe(notifications)
})

test("an online browser shows its routes in the hub's order, an offline one how it last came", async () => {
  const online = { ...THIS, routes: [LAN_TCP, RELAY_QUIC], last_route: RELAY_QUIC }
  const offline = { ...PHONE, routes: [], last_route: RELAY_QUIC }
  const unknown = { ...PHONE, id: "old", routes: [], last_route: null }
  const { store } = signedInStore(fakeServer([online, offline, unknown]).fetch)
  const container = mountList(store)
  await act(() => store.getState().refreshDevices())

  const rows = [...container.querySelectorAll(DEVICE_ROW)]
  expect(rows.map((row) => row.querySelector(DEVICE_ROUTES)?.textContent ?? null)).toEqual(["LAN · TCP, Relay · QUIC", null, null])
  expect(rows.map((row) => row.querySelector(DEVICE_LAST_ROUTE)?.textContent ?? null)).toEqual([null, lastRouteLabel(RELAY_QUIC), null])
  expect(lastRouteLabel(RELAY_QUIC)).toBe("Last via Relay")
})

test.each([
  ["each open route", { ...THIS, routes: [LAN_TCP, RELAY_QUIC], last_route: LAN_TCP }, [routeDetail(LAN_TCP), routeDetail(RELAY_QUIC)]],
  ["the last route", { ...THIS, routes: [], last_route: RELAY_QUIC }, [routeDetail(RELAY_QUIC)]],
  ["no route", THIS, []],
])("a browser's details list %s with its protocol", async (_, device, shown) => {
  const { store } = signedInStore(fakeServer([device]).fetch)
  const container = mountList(store)
  await act(() => store.getState().refreshDevices())

  const row = container.querySelector(`${DEVICE_ROW}[data-device-id="${device.id}"]`)!
  await click([...row.querySelectorAll("button")].find((button) => button.textContent === device.label)!)

  expect([...document.querySelectorAll(`${DEVICE_DETAILS} ${DEVICE_CONNECTIONS} li`)].map((item) => item.textContent)).toEqual(shown)
})

test("signing out from a browser's details signs it out and closes them", async () => {
  const { fetch, asked } = fakeServer([THIS, PHONE])
  const { store } = signedInStore(fetch)
  const container = mountList(store)
  await act(() => store.getState().refreshDevices())
  const row = container.querySelector(`${DEVICE_ROW}[data-device-id="${PHONE.id}"]`)!
  await click([...row.querySelectorAll("button")].find((button) => button.textContent === PHONE.label)!)

  await click(document.querySelector('[data-testid="device-details-sign-out"]'))

  expect(asked).toContain(`DELETE ${devicePath(PHONE.id)}`)
  expect(document.querySelector(DEVICE_DETAILS)).toBeNull()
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

function shownLink() {
  const link = document.querySelector(PAIR_LINK)
  return {
    host: link?.querySelector("figcaption")?.textContent,
    qr: link?.querySelector('[data-testid="qr-code"] path')?.getAttribute("d"),
  }
}

function pickInterface(index: number) {
  const select = document.querySelector(PAIR_INTERFACE) as HTMLSelectElement
  const setValue = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value")!.set!
  act(() => {
    setValue.call(select, String(index))
    select.dispatchEvent(new Event("change", { bubbles: true }))
  })
}

async function openPairing() {
  await click(document.querySelector(PAIR_DEVICE))
  await act(async () => undefined)
}

async function closePairing() {
  await act(async () => {
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }))
  })
}

test("pairing a device shows the likeliest interface's code and a copyable link, and counts down to its expiry", async () => {
  jest.useFakeTimers()
  const copied: string[] = []
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: { writeText: async (text: string) => void copied.push(text) },
  })
  const server = fakeServer([THIS])
  const { store } = signedInStore(server.fetch)
  mount(store, <PairDeviceDialog />)

  await openPairing()
  await click(document.querySelector('[data-testid="copy-pair-link"]'))

  expect([...document.querySelectorAll(`${PAIR_INTERFACE} option`)].map((option) => option.textContent)).toEqual([
    "tailscale0 · fd7a:115c:a1e0::2",
    "wlan0 · 192.168.1.20",
    "lo · 127.0.0.1",
  ])
  expect(document.querySelectorAll(PAIR_LINK)).toHaveLength(1)
  expect(shownLink()).toEqual({ host: "[fd7a:115c:a1e0::2]:22837", qr: QR.path })
  expect(copied).toEqual([TAILSCALE_LINK.url])
  expect(document.querySelector(PAIR_EXPIRY)?.textContent).toBe("Expires in 5:00")
  expect(document.body.textContent).toContain(LINK_SECRET)
  expect(document.querySelector('[data-testid="pair-advice"]')).toBeNull()

  await act(async () => jest.advanceTimersByTime(CODE_LIFETIME_MS))
  expect(document.querySelector('[data-testid="pair-link-expired"]')?.textContent).toBe(LINK_EXPIRED)
  expect(document.querySelector(PAIR_LINK)).toBeNull()

  await click(document.querySelector('[data-testid="mint-again"]'))
  await act(async () => undefined)
  expect(server.asked.filter((asked) => asked === `POST ${DEVICE_INVITATIONS_PATH}`)).toHaveLength(2)
  expect(document.querySelectorAll(PAIR_LINK)).toHaveLength(1)
})

test("a device signing in with the code shows who, lists the devices again, and offers another pairing", async () => {
  const server = fakeServer([THIS])
  server.pairing = PAIRING
  const { store } = signedInStore(server.fetch)
  mount(store, <PairDeviceDialog />)
  await openPairing()

  await act(async () => server.outcomes.shift()!({ state: "pending" }))
  await act(async () => server.outcomes.shift()!({ state: "signed_in", label: PHONE.label, address: PHONE_ADDRESS }))

  expect(server.asked.filter((asked) => asked === `GET ${invitationPath(PAIRING)}`)).toHaveLength(2)
  expect(document.querySelector(PAIR_SIGNED_IN)?.textContent).toBe(signedInText(PHONE.label, PHONE_ADDRESS))
  expect(document.querySelector(PAIR_LINK)).toBeNull()
  expect(server.asked).toContain(`GET ${DEVICES_PATH}`)

  await click(document.querySelector('[data-testid="pair-another"]'))
  await act(async () => undefined)
  expect(server.asked.filter((asked) => asked === `POST ${DEVICE_INVITATIONS_PATH}`)).toHaveLength(2)
  expect(document.querySelectorAll(PAIR_LINK)).toHaveLength(1)
})

test.each([
  ["expired", '[data-testid="pair-link-expired"]', LINK_EXPIRED],
  ["cancelled", '[data-testid="pair-link-cancelled"]', LINK_CANCELLED],
] as const)("a code %s on the server offers a new one", async (state, selector, text) => {
  const server = fakeServer([THIS])
  server.pairing = PAIRING
  const { store } = signedInStore(server.fetch)
  mount(store, <PairDeviceDialog />)
  await openPairing()

  await act(async () => server.outcomes.shift()!({ state }))

  expect(document.querySelector(selector)?.textContent).toBe(text)
  expect(document.querySelector(PAIR_LINK)).toBeNull()
  expect(document.querySelector('[data-testid="mint-again"]')).not.toBeNull()
})

test("closing the dialog stops asking what became of its code", async () => {
  const server = fakeServer([THIS])
  server.pairing = PAIRING
  const { store } = signedInStore(server.fetch)
  mount(store, <PairDeviceDialog />)
  await openPairing()
  expect(server.watches.map((signal) => signal?.aborted)).toEqual([false])

  await closePairing()

  expect(server.watches.map((signal) => signal?.aborted)).toEqual([true])
})

test("picking another interface swaps the code and link, and the next pairing starts at it", async () => {
  const { store } = signedInStore(fakeServer([THIS]).fetch)
  mount(store, <PairDeviceDialog />)
  await openPairing()

  pickInterface(1)
  expect(shownLink()).toEqual({ host: "192.168.1.20:22837", qr: OTHER_QR.path })
  await closePairing()
  expect(document.querySelector(PAIR_LINK)).toBeNull()
  await openPairing()

  expect((document.querySelector(PAIR_INTERFACE) as HTMLSelectElement).value).toBe("1")
  expect(shownLink()).toEqual({ host: "192.168.1.20:22837", qr: OTHER_QR.path })
})

test("a remembered interface the server no longer offers falls back to the likeliest", async () => {
  localStorage.setItem(PAIR_INTERFACE_KEY, JSON.stringify({ interface: "eth9", address: "10.9.9.9:22837" }))
  const { store } = signedInStore(fakeServer([THIS]).fetch)
  mount(store, <PairDeviceDialog />)

  await openPairing()

  expect(shownLink()).toEqual({ host: "[fd7a:115c:a1e0::2]:22837", qr: QR.path })
})

test("a server on loopback alone shows its link, and why no other device reaches it", async () => {
  const { store } = signedInStore(fakeServer([THIS], null, [LOOPBACK_LINK], LOOPBACK_ONLY).fetch)
  mount(store, <PairDeviceDialog />)

  await openPairing()

  expect(document.querySelector(PAIR_INTERFACE)?.textContent).toBe("lo · 127.0.0.1")
  expect(shownLink()).toEqual({ host: "127.0.0.1:22837", qr: LOOPBACK_QR.path })
  expect(document.querySelector('[data-testid="pair-advice"]')?.textContent).toBe(LOOPBACK_ONLY)
})

test("a refused pairing shows why", async () => {
  const { store } = signedInStore(fakeServer([THIS], { status: INTERNAL_SERVER_ERROR, body: NO_CODE }).fetch)
  mount(store, <PairDeviceDialog />)

  await openPairing()

  expect(document.querySelector('[data-testid="pair-error"]')?.textContent).toBe(NO_CODE)
  expect(document.querySelector(PAIR_LINK)).toBeNull()
})

test("connect is the first device choice, with its HTTPS link and QR, without overriding a remembered interface", async () => {
  const copied: string[] = []
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: { writeText: async (text: string) => void copied.push(text) },
  })
  const { store } = signedInStore(fakeServer([THIS], null, [CONNECT_LINK, ...PAIR_LINKS]).fetch)
  mount(store, <PairDeviceDialog />)
  await openPairing()
  expect(document.querySelector(`${PAIR_INTERFACE} option`)?.textContent).toBe("caudra connect · device.example.test")
  expect(shownLink()).toEqual({ host: "https://device.example.test", qr: QR.path })
  await click(document.querySelector('[data-testid="copy-pair-link"]'))
  expect(copied).toEqual([CONNECT_LINK.url])

  pickInterface(2)
  await closePairing()
  await openPairing()
  expect(shownLink()).toEqual({ host: "192.168.1.20:22837", qr: OTHER_QR.path })

  pickInterface(0)
  await closePairing()
  await openPairing()
  expect(shownLink()).toEqual({ host: "https://device.example.test", qr: QR.path })
})

test("pairing shows connect's certificate wait while direct links remain usable", async () => {
  const { store } = signedInStore(fakeServer([THIS], null, PAIR_LINKS, undefined, CONNECT_WAITING).fetch)
  mount(store, <PairDeviceDialog />)
  await openPairing()
  expect(document.querySelector('[data-testid="connect-waiting"]')?.textContent).toBe(CONNECT_WAITING)
  expect(shownLink()).toEqual({ host: "[fd7a:115c:a1e0::2]:22837", qr: QR.path })
})
