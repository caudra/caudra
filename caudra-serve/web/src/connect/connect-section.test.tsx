import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { CAP_NOTICE, CONNECT_DISABLE_PATH, CONNECT_PATH, CONNECT_ROTATE_PATH, DIRECT_MISSING, DIRECT_NONE, DIRECT_OFF, DIRECT_WAITING, FLOODED_LOG, FOREIGN_CERTIFICATE, HTTP3_STATES, LABEL_PENDING, LABEL_PENDING_STATUS, MAYBE_ROTATED_AWAY, MORE_FOREIGN, MOVED_REFUSAL, ROTATE_HERE, ROTATE_LABEL, ROTATED_AWAY, ROTATING_LABEL, ROTATION_PENDING_HERE, ROTATION_PENDING_LABEL, SUSPENDED_CONNECT, SUSPENDED_LABEL, TRANSPARENCY_CHECKED, TRANSPARENCY_UNKNOWN, TRUST_MODEL_URL, TUNNEL_TRANSPORTS, connectApi, connectChangeSchema, connectStatusSchema, type ConnectStatus } from "@/connect/api"
import { FOREIGN_HOLD, WAITING_FOR_CERTIFICATE, WAITING_FOR_TUNNEL } from "#web/connect/connect-parts"
import { ConnectSection, CONNECT_UNAVAILABLE, KEEPS_CURRENT, MOVE_BACK_CONNECT, MOVE_CONNECT } from "#web/connect/connect-section"
import { REFRESH_MS, STARTING_REFRESH_MS, STEP_LABELS, STEP_STATES } from "@/connect/progress"
import { DIRECT_VIA, ROUTE_PATHS } from "@/lib/route"
import { createAppStore, DEVICE_TOKEN, StoreContext } from "@/store"
import { Routed } from "#web/test/router"

const HOST = "k7q2mz4xnv5r3tbw6hjd2cpgea.device.eu.d.example.test"
const ROTATED_HOST = "q3v7xk2mnd4rw5tbj6hc2pegaa.device.eu.d.example.test"
const DEVICE_HOST = "device.us.d.example.test"
const KEPT_HOST = "m4r7xk2qnd5vw3tbj6hc2pegaa.device.eu.d.example.test"
const PAGE_HOST = "p5w2nk7xmd3rv4tbq6hj2cgeaa.device.eu.d.example.test"
const ROTATION_REFUSED = "The relay refused the new address: relay answered 400 (InvalidRequest): malformed. Rotate again."
const SIGN_IN_URL = `https://${ROTATED_HOST}/#code=one-time`
const ROTATION_LIMIT = "The relay takes no more address changes today. The current address keeps working, and this server tries again later."
const ROTATION_OFF = "caudra connect is off. Turn it on with caudra connect before you rotate its address."
const NOW = Date.UTC(2026, 10, 15)
const IPV6_CANDIDATE = "[2001:db8::22]:41641"
const PUBLIC_CANDIDATE = "203.0.113.7:51234"
const TAILSCALE_CANDIDATE = "100.64.0.2:41641"
const LAN_CANDIDATE = "192.168.1.20:41641"
const PEERS_COUNTED = "1 direct, 2 through the relay"
const REFUSED = "The relay refused this request"
const STALE = "The connect device changed since confirmation. Refresh its status and confirm the move again."
const BUSY = "caudra connect is busy with another change. Try again in a moment."
const OFF: ConnectStatus = { state: "off", hosted: true, device_id: null, device_location: null, move_required: false, host: null, device_host: null, relay: null, location: null, location_auto: true, certificate_valid_until: null, tunnel_error: null, certificate_error: null, suspended: null, client_networks_capped_until: null, label_pending: false, rotation_pending: null, rotation_refused: null, tunnel_transport: null, http3: null, direct: false, direct_candidates: [], direct_missing: [], peers: null, transparency: { checked_at: null, error: null, overflow: null, foreign: [], omitted: 0 }, kept: [] }
const ONLINE: ConnectStatus = { ...OFF, state: "online", host: HOST, certificate_valid_until: NOW + 60_000 }
const mounted: Root[] = []
const CONTACT = "abuse@caudra.ai"
const SUSPENSION = { reason: "phishing", reason_label: "phishing", contact: CONTACT, message: REFUSED, time: NOW }
const CAP_DURATION = 60_000
const SEARCH_FAILED = "the certificate transparency search answered HTTP 502"
const FOREIGN = { serial: "03a1b2c3", issuer: "C=US, O=Let's Encrypt, CN=R11", not_before: NOW, not_after: NOW + 60_000, link: "https://crt.sh/?id=42" }
const FLOODED_COUNT = 9000
const OMITTED_COUNT = 3
globalThis.IS_REACT_ACT_ENVIRONMENT = true

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

/** The reason the server gives with each status a refused change answers. */
const REASON_BY_STATUS: Record<number, string> = { 409: "off", 502: "failed" }

function refusal(error: string, reason: string, status = 409) {
  return Response.json({ error, reason }, { status })
}

function server(initial = OFF, readStatus?: () => Promise<Response>) {
  const opened: string[] = []
  const asked: { path: string; method: string; token: string | null }[] = []
  const bodies: unknown[] = []
  const fake = {
    status: initial,
    refusal: false,
    staleOnce: null as ConnectStatus | null,
    suspendOnce: false,
    busyOnce: false,
    rotated: { ...ONLINE, host: ROTATED_HOST } as ConnectStatus,
    rotationRefusal: null as string | null,
    rotationFailure: 409,
    rotationGate: null as Promise<void> | null,
    fetch: async (path: string, init?: RequestInit) => {
      if (!path.startsWith(CONNECT_PATH)) return new Promise<Response>(() => undefined)
      const method = init?.method ?? "GET"
      asked.push({ path, method, token: new Headers(init?.headers).get("Authorization") })
      if (init?.body) bodies.push(JSON.parse(String(init.body)))
      if (method === "GET" && readStatus) return readStatus()
      if (method === "POST" && fake.suspendOnce) {
        fake.suspendOnce = false
        fake.status = { ...OFF, suspended: SUSPENSION }
        return refusal(SUSPENDED_CONNECT, "suspended")
      }
      if (method === "POST" && fake.staleOnce) {
        fake.status = fake.staleOnce
        fake.staleOnce = null
        return refusal(STALE, MOVED_REFUSAL)
      }
      if (method === "POST" && fake.busyOnce) {
        fake.busyOnce = false
        return refusal(BUSY, "busy")
      }
      if (fake.refusal) return refusal(REFUSED, REASON_BY_STATUS[502], 502)
      if (path === CONNECT_ROTATE_PATH) {
        await fake.rotationGate
        if (fake.rotationRefusal) return refusal(fake.rotationRefusal, REASON_BY_STATUS[fake.rotationFailure], fake.rotationFailure)
        fake.status = fake.rotated
        return Response.json(fake.status)
      }
      if (method === "DELETE") fake.status = OFF
      else if (path === CONNECT_DISABLE_PATH) fake.status = { ...fake.status, state: "off" }
      else if (method === "POST") fake.status = ONLINE
      return Response.json(fake.status)
    },
  }
  const store = createAppStore({
    fetch: fake.fetch,
    storage: { getItem: (key) => key === DEVICE_TOKEN ? "token" : null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
    page: { protocol: "https:", host: PAGE_HOST, assign: (url) => { opened.push(url) } },
  })
  return { fake, store, asked, bodies, opened }
}

async function mount(store: ReturnType<typeof createAppStore>) {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () => root.render(<StoreContext.Provider value={store}><Routed><ConnectSection /></Routed></StoreContext.Provider>))
  return container
}

async function click(label: string, parent: ParentNode = document) {
  const button = [...parent.querySelectorAll("button")].find((button) => button.textContent === label)!
  await act(async () => button.click())
}

function button(label: string, parent: ParentNode = document) {
  return [...parent.querySelectorAll("button")].find((button) => button.textContent === label)
}

/** Opens the details dialog and returns it. */
async function details() {
  await act(async () => (document.querySelector('[data-testid="connect-open-details"]') as HTMLElement).click())
  return document.querySelector('[data-testid="connect-details"]')!
}

test("an unavailable experiment explains how to enable it and offers no actions", async () => {
  const { store } = server({ ...OFF, state: "unavailable" })
  const container = await mount(store)
  expect(container.textContent).toContain(CONNECT_UNAVAILABLE)
  expect(container.querySelectorAll("button")).toHaveLength(0)
})

test("a suspension survives a refresh and must be forgotten before enabling", async () => {
  const { store, asked } = server({ ...OFF, host: HOST, suspended: SUSPENSION })
  const container = await mount(store)
  await act(async () => store.getState().refreshConnect())
  expect(container.textContent).toContain(SUSPENDED_CONNECT)
  expect(container.textContent).toContain(CONTACT)
  expect(container.querySelector('[data-testid="connect-status"]')?.textContent).toBe(SUSPENDED_LABEL)
  expect(container.querySelector('[data-testid="connect-url"]')).toBeNull()
  expect(container.textContent).toContain(SUSPENSION.message)
  expect(button("Enable", container)).toBeUndefined()
  expect(container.querySelector('[data-testid="connect-open-details"]')).toBeNull()
  await click("Forget", container)
  await act(async () => (document.querySelector('[data-testid="confirm-forget-connect"]') as HTMLElement).click())
  expect(store.getState().connectStatus?.suspended).toBeNull()
  await click("Enable", container)
  expect(asked.some(({ method }) => method === "POST")).toBe(true)
})

test.each([true, false])("a network cap notice is shown only before it expires: %s", async (future) => {
  const until = Date.now() + (future ? CAP_DURATION : -CAP_DURATION)
  const { store } = server({ ...ONLINE, client_networks_capped_until: until })
  await mount(store)
  expect((await details()).textContent?.includes(CAP_NOTICE)).toBe(future)
})

test.each<[Partial<ConnectStatus>, string | null, string | null]>([
  [{ tunnel_transport: "quic", http3: "on" }, TUNNEL_TRANSPORTS.quic, HTTP3_STATES.on],
  [{ tunnel_transport: "websocket", http3: "relay_without_udp" }, TUNNEL_TRANSPORTS.websocket, HTTP3_STATES.relay_without_udp],
  [{}, null, null],
])("an online tunnel says what carries it and whether HTTP/3 is on: %j", async (fields, tunnel, http3) => {
  const { store } = server({ ...ONLINE, ...fields })
  await mount(store)
  const dialog = await details()
  expect(dialog.querySelector("[data-testid=connect-tunnel]")?.textContent ?? null).toBe(tunnel)
  expect(dialog.querySelector("[data-testid=connect-http3]")?.textContent ?? null).toBe(http3)
})

test.each<[Partial<ConnectStatus>, string, string | null]>([
  [{}, DIRECT_OFF, null],
  [{ direct: true }, DIRECT_WAITING, null],
  [
    { direct: true, direct_candidates: [{ address: IPV6_CANDIDATE, via: "ipv6" }, { address: PUBLIC_CANDIDATE, via: "public" }], peers: { direct: 1, relayed: 2 } },
    `${IPV6_CANDIDATE} (${DIRECT_VIA.ipv6}), ${PUBLIC_CANDIDATE} (${DIRECT_VIA.public})`,
    PEERS_COUNTED,
  ],
  [{ peers: { direct: 0, relayed: 3 } }, DIRECT_OFF, null],
])("the details say where clients reach the server directly and how many do: %j", async (fields, addresses, peers) => {
  const { store } = server({ ...ONLINE, ...fields })
  await mount(store)
  const dialog = await details()
  expect(dialog.querySelector("[data-testid=connect-direct-addresses]")?.textContent).toBe(addresses)
  expect(dialog.querySelector("[data-testid=connect-direct-peers]")?.textContent ?? null).toBe(peers)
})

test.each<[Partial<ConnectStatus>, string, string[]]>([
  [{ direct: true, tunnel_transport: "websocket", direct_missing: ["tunnel_not_quic"] }, DIRECT_NONE, [DIRECT_MISSING.tunnel_not_quic]],
  [{ direct: true, direct_missing: ["relay_unreported", "no_ipv6"] }, DIRECT_NONE, [DIRECT_MISSING.relay_unreported, DIRECT_MISSING.no_ipv6]],
  [{ direct: true, direct_candidates: [{ address: PUBLIC_CANDIDATE, via: "public" }], direct_missing: ["no_ipv6"] }, `${PUBLIC_CANDIDATE} (${DIRECT_VIA.public})`, [DIRECT_MISSING.no_ipv6]],
  [{ direct_missing: ["no_ipv6"] }, DIRECT_OFF, []],
  [
    { direct: true, direct_candidates: [{ address: TAILSCALE_CANDIDATE, via: "tailscale" }, { address: LAN_CANDIDATE, via: "lan" }], direct_missing: ["relay_unreported", "no_ipv6"] },
    `${TAILSCALE_CANDIDATE} (${ROUTE_PATHS.tailscale}), ${LAN_CANDIDATE} (${ROUTE_PATHS.lan})`,
    [DIRECT_MISSING.relay_unreported, DIRECT_MISSING.no_ipv6],
  ],
])("the details say why direct connections lack a public address: %j", async (fields, addresses, missing) => {
  const { store } = server({ ...ONLINE, ...fields })
  await mount(store)
  const dialog = await details()
  expect(dialog.querySelector("[data-testid=connect-direct-addresses]")?.textContent).toBe(addresses)
  expect([...dialog.querySelectorAll("[data-testid=connect-direct-missing]")].map((line) => line.textContent)).toEqual(missing)
})

test("a foreign certificate shows a warning with its serial, issuer, validity, and log entry", async () => {
  const { store } = server({ ...ONLINE, transparency: { checked_at: NOW, error: null, overflow: null, foreign: [FOREIGN, { ...FOREIGN, serial: "04", link: "javascript:alert(1)" }], omitted: OMITTED_COUNT } })
  const container = await mount(store)
  const warnings = [...container.querySelectorAll('[data-testid="connect-foreign-certificate"]')]
  expect(warnings).toHaveLength(2)
  for (const warning of warnings) {
    expect(warning.getAttribute("role")).toBe("alert")
    expect(warning.textContent).toContain(FOREIGN_CERTIFICATE)
    expect(warning.textContent).toContain(FOREIGN.issuer)
    expect(warning.textContent).toContain(new Date(FOREIGN.not_before).toLocaleString())
    expect(warning.textContent).toContain(new Date(FOREIGN.not_after).toLocaleString())
  }
  expect(warnings[0].textContent).toContain(FOREIGN.serial)
  expect([...warnings[0].querySelectorAll("a")].map((link) => link.getAttribute("href"))).toEqual([FOREIGN.link, TRUST_MODEL_URL])
  expect([...warnings[1].querySelectorAll("a")].map((link) => link.getAttribute("href"))).toEqual([TRUST_MODEL_URL])
  expect(container.querySelector('[data-testid="connect-omitted-foreign"]')?.textContent).toBe(`${OMITTED_COUNT} ${MORE_FOREIGN}`)
})

test.each<[ConnectStatus["transparency"], string | null, boolean]>([
  [{ checked_at: NOW, error: null, overflow: null, foreign: [], omitted: 0 }, TRANSPARENCY_CHECKED, true],
  [{ checked_at: NOW, error: SEARCH_FAILED, overflow: null, foreign: [], omitted: 0 }, TRANSPARENCY_UNKNOWN, true],
  [{ checked_at: null, error: SEARCH_FAILED, overflow: null, foreign: [], omitted: 0 }, TRANSPARENCY_UNKNOWN, false],
  [{ checked_at: null, error: null, overflow: null, foreign: [], omitted: 0 }, null, false],
])("the transparency watch %j reads %s", async (transparency, said, showsTime) => {
  const { store } = server({ ...ONLINE, transparency })
  const container = await mount(store)
  const line = (await details()).querySelector('[data-testid="connect-transparency"]')?.textContent ?? null
  if (said === null) return expect(line).toBeNull()
  expect(line).toContain(said)
  if (transparency.error) expect(line).toContain(transparency.error)
  expect(line?.includes(new Date(NOW).toLocaleString())).toBe(showsTime)
  expect(container.querySelector('[data-testid="connect-foreign-certificate"]')).toBeNull()
  expect(container.querySelector('[data-testid="connect-flooded-log"]')).toBeNull()
  expect(container.querySelector('[data-testid="connect-omitted-foreign"]')).toBeNull()
})

test("a flooded log is a warning of its own beside the last check", async () => {
  const { store } = server({ ...ONLINE, transparency: { checked_at: NOW, error: null, overflow: FLOODED_COUNT, foreign: [], omitted: 0 } })
  const container = await mount(store)
  const warning = container.querySelector('[data-testid="connect-flooded-log"]')
  expect(warning?.getAttribute("role")).toBe("alert")
  expect(warning?.textContent).toContain(FLOODED_LOG)
  expect(warning?.textContent).toContain(String(FLOODED_COUNT))
  expect([...warning!.querySelectorAll("a")].map((link) => link.getAttribute("href"))).toEqual([TRUST_MODEL_URL])
  expect((await details()).querySelector('[data-testid="connect-transparency"]')?.textContent).toContain(TRANSPARENCY_CHECKED)
})

test("a status from before the flood warning reads as not flooded", () => {
  const { transparency } = connectStatusSchema.parse({ ...ONLINE, transparency: { checked_at: NOW, error: null, foreign: [] } })
  expect(transparency.overflow).toBeNull()
})

test("a label the relay has not accepted shows no address and says why", async () => {
  const { store } = server({ ...ONLINE, host: null, label_pending: true })
  const container = await mount(store)
  expect(container.querySelector('[data-testid="connect-url"]')).toBeNull()
  expect(container.querySelector('[data-testid="connect-label-pending"]')?.textContent).toBe(LABEL_PENDING)
  expect(container.querySelector('[data-testid="connect-status"]')?.textContent).toBe(LABEL_PENDING_STATUS)
})

test("a suspension discovered during enable does not ask to move", async () => {
  const { store, fake } = server()
  const container = await mount(store)
  fake.suspendOnce = true
  await click("Enable", container)
  expect(document.querySelector('[role="alertdialog"]')).toBeNull()
  expect(store.getState().connectStatus?.suspended).toEqual(SUSPENSION)
})

test.each<[string, ConnectStatus]>([
  ["a device that needs no move", { ...OFF, device_id: "old", device_location: "eu" }],
  ["a device that needs a move", { ...OFF, host: HOST, device_id: "old", move_required: true }],
])("a busy enable for %s says to try again and does not ask to move", async (_, initial) => {
  const { store, fake, bodies } = server(initial)
  const container = await mount(store)
  fake.busyOnce = true
  await click("Enable", container)
  if (initial.move_required) await act(async () => (document.querySelector('[data-testid="confirm-move-connect"]') as HTMLElement).click())
  expect(bodies).toHaveLength(1)
  expect(document.querySelector('[role="alertdialog"]')).toBeNull()
  expect(container.querySelector('[role="alert"]')?.textContent).toBe(BUSY)
  expect(store.getState().connectBusy).toBeNull()
})

test.each(["tunnel_error", "certificate_error"] as const)("recovering %s does not hide the other error", async (first) => {
  const { store, fake } = server({ ...ONLINE, tunnel_error: REFUSED, certificate_error: REFUSED })
  const container = await mount(store)
  expect(container.querySelectorAll('[role="alert"]')).toHaveLength(2)
  fake.status = { ...fake.status, [first]: null }
  await act(async () => store.getState().refreshConnect())
  expect(container.querySelectorAll('[role="alert"]')).toHaveLength(1)
  expect(container.querySelector('[data-testid="connect-status"]')?.textContent).toBe("Error")
  fake.status = { ...fake.status, tunnel_error: null, certificate_error: null, certificate_valid_until: Date.now() + 60_000 }
  await act(async () => store.getState().refreshConnect())
  expect(container.querySelectorAll('[role="alert"]')).toHaveLength(0)
  expect(container.querySelector('[data-testid="connect-status"]')?.textContent).toBe("Online")
})

test("connect enables, disables, and forgets only after confirmation", async () => {
  const { store, asked } = server()
  const container = await mount(store)
  await click("Enable", container)
  expect(container.querySelector('[data-testid="connect-url"]')?.textContent).toBe(`https://${HOST}`)
  const dialog = await details()
  await click("Disable", dialog)
  expect(store.getState().connectStatus?.state).toBe("off")
  expect(store.getState().connectStatus?.host).toBe(HOST)
  await click("Forget", dialog)
  expect(asked.some(({ method }) => method === "DELETE")).toBe(false)
  await click("Cancel")
  expect(asked.some(({ method }) => method === "DELETE")).toBe(false)
  await click("Forget", dialog)
  await act(async () => (document.querySelector('[data-testid="confirm-forget-connect"]') as HTMLElement).click())
  expect(store.getState().connectStatus).toEqual(OFF)
  expect(asked).toEqual([
    { path: CONNECT_PATH, method: "GET", token: "Bearer token" },
    { path: CONNECT_PATH, method: "POST", token: "Bearer token" },
    { path: CONNECT_DISABLE_PATH, method: "POST", token: "Bearer token" },
    { path: CONNECT_PATH, method: "DELETE", token: "Bearer token" },
  ])
})

test("a refused action shows the server's reason and releases the controls", async () => {
  const { store, fake } = server()
  const container = await mount(store)
  fake.refusal = true
  await click("Enable", container)
  expect(container.querySelector('[role="alert"]')?.textContent).toBe(REFUSED)
  expect(container.querySelector('[data-testid="connect-status"]')?.textContent).toBe("Error")
  expect(store.getState().connectBusy).toBeNull()
  expect(container.querySelector("button")?.disabled).toBe(false)
})

test("a status read started before a change cannot overwrite the change", async () => {
  let finish!: (response: Response) => void
  const { store } = server(OFF, () => new Promise<Response>((resolve) => { finish = resolve }))
  const listing = store.getState().refreshConnect()
  await store.getState().changeConnect("enable")
  finish(Response.json(OFF))
  await listing
  expect(store.getState().connectStatus).toEqual(ONLINE)
})

test("a pending change blocks duplicate actions and status polls", async () => {
  const { store, asked } = server()
  const changing = store.getState().changeConnect("enable")
  expect(store.getState().connectBusy).toBe("enable")
  await store.getState().changeConnect("enable")
  await store.getState().refreshConnect()
  await changing
  expect(asked).toEqual([{ path: CONNECT_PATH, method: "POST", token: "Bearer token" }])
  expect(store.getState().connectBusy).toBeNull()
})

test("location changes send a validated JSON body", async () => {
  let request: RequestInit | undefined
  const api = connectApi(async (_path, init) => {
    request = init
    return Response.json(OFF)
  }, { getItem: () => "token", setItem: () => undefined, removeItem: () => undefined })
  await api.change("enable", "us")
  expect(request?.method).toBe("POST")
  expect(new Headers(request?.headers).get("Content-Type")).toBe("application/json")
  expect(JSON.parse(String(request?.body))).toEqual({ location: "us" })
  expect(connectChangeSchema.safeParse({ location: "asia" }).success).toBe(false)
})

test("automatic location shows the selected region", async () => {
  const location = { id: "eu", name: "Europe (Falkenstein, Germany)" }
  const { store } = server({ ...ONLINE, location })
  await mount(store)
  const dialog = await details()
  expect(dialog.querySelector('[aria-label="Location"]')?.textContent).toContain("Closest (automatic)")
  expect(dialog.querySelector('[data-testid="connect-location"]')?.textContent).toBe(`${location.name} · chosen automatically`)
})

test("a self-hosted relay has no hosted location select", async () => {
  const { store } = server({ ...ONLINE, hosted: false, location_auto: false, relay: "https://relay.example.test" })
  await mount(store)
  expect((await details()).querySelector('[aria-label="Location"]')).toBeNull()
})

test("enabling a legacy hosted address confirms the move to auto", async () => {
  const { store, asked } = server({ ...OFF, host: HOST, move_required: true, relay: "https://relay.caudra.net" })
  const container = await mount(store)
  await click("Enable", container)
  expect(document.querySelector('[role="alertdialog"]')).not.toBeNull()
  expect(asked.some(({ method }) => method === "POST")).toBe(false)
  await click("Cancel")
  expect(asked.some(({ method }) => method === "POST")).toBe(false)
  await click("Enable", container)
  await act(async () => (document.querySelector('[data-testid="confirm-move-connect"]') as HTMLElement).click())
  expect(asked.some(({ method }) => method === "POST")).toBe(true)
})

test("a fixed hosted mismatch confirms, refreshes a stale device and asks again", async () => {
  const initial: ConnectStatus = { ...OFF, host: HOST, device_id: "old", move_required: true, location_auto: false, location: { id: "eu", name: "Europe" } }
  const { store, fake, bodies } = server(initial)
  const container = await mount(store)
  expect((await details()).querySelector('[aria-label="Location"]')).not.toBeNull()
  await click("Enable", container)
  expect(bodies).toEqual([])
  fake.staleOnce = { ...initial, device_id: "new" }
  await act(async () => (document.querySelector('[data-testid="confirm-move-connect"]') as HTMLElement).click())
  expect(bodies).toEqual([{ expected_device_id: "old" }])
  expect(store.getState().connectStatus?.device_id).toBe("new")
  expect(document.querySelector('[role="alertdialog"]')).not.toBeNull()
  expect(container.textContent).toContain(STALE)
  await act(async () => (document.querySelector('[data-testid="confirm-move-connect"]') as HTMLElement).click())
  expect(bodies).toEqual([{ expected_device_id: "old" }, { expected_device_id: "new" }])
})

test.each<[string, ConnectStatus["kept"], string | null]>([
  ["back to the address kept there", [{ location: "eu", host: KEPT_HOST }], DEVICE_HOST],
  ["to a new address", [], DEVICE_HOST],
  ["from a pending registration", [], null],
])("moving to a fixed hosted location says it moves %s", async (_, kept, deviceHost) => {
  const { store } = server({ ...OFF, host: deviceHost && HOST, device_host: deviceHost, device_id: "old", device_location: "us", move_required: true, location_auto: false, location: { id: "eu", name: "Europe" }, kept })
  const container = await mount(store)
  await click("Enable", container)
  const dialog = document.querySelector('[role="alertdialog"]')?.textContent
  expect(dialog?.includes(KEEPS_CURRENT)).toBe(deviceHost !== null)
  expect(dialog?.includes(`https://${KEPT_HOST}`)).toBe(kept.length > 0)
  expect(dialog?.includes(MOVE_BACK_CONNECT)).toBe(kept.length > 0)
  expect(dialog?.includes(MOVE_CONNECT)).toBe(kept.length === 0)
})

test("every stale confirmation asks again even when refreshed status does not need a move", async () => {
  const initial: ConnectStatus = { ...OFF, host: HOST, device_id: "old", move_required: true }
  const { store, fake, bodies } = server(initial)
  const container = await mount(store)
  await click("Enable", container)
  fake.staleOnce = { ...initial, device_id: "new", move_required: false, device_location: "eu" }
  await act(async () => (document.querySelector('[data-testid="confirm-move-connect"]') as HTMLElement).click())
  expect(bodies).toEqual([{ expected_device_id: "old" }])
  expect(store.getState().connectStatus?.device_id).toBe("new")
  expect(document.querySelector('[role="alertdialog"]')).not.toBeNull()
  await act(async () => (document.querySelector('[data-testid="confirm-move-connect"]') as HTMLElement).click())
  expect(bodies).toEqual([{ expected_device_id: "old" }, { expected_device_id: "new" }])
})

test("an unconfirmed enable omits the device id and asks after a refreshed conflict", async () => {
  const initial: ConnectStatus = { ...OFF, device_id: "old", device_location: "eu" }
  const { store, fake, bodies } = server(initial)
  const container = await mount(store)
  fake.staleOnce = { ...initial, device_id: "new" }
  await click("Enable", container)
  expect(bodies).toEqual([{}])
  expect(document.querySelector('[role="alertdialog"]')).not.toBeNull()
  await act(async () => (document.querySelector('[data-testid="confirm-move-connect"]') as HTMLElement).click())
  expect(bodies).toEqual([{}, { expected_device_id: "new" }])
})

async function confirmRotation() {
  await click(ROTATE_LABEL, await details())
  await act(async () => (document.querySelector('[data-testid="confirm-rotate-connect"]') as HTMLElement).click())
}

test("rotating asks first, then shows the new address", async () => {
  const { store, asked, opened } = server(ONLINE)
  const container = await mount(store)
  await click(ROTATE_LABEL, await details())
  const dialog = document.querySelector('[role="alertdialog"]')?.textContent
  expect(dialog).toContain(`https://${HOST}`)
  expect(dialog).not.toContain(ROTATE_HERE)
  await click("Cancel")
  expect(asked.some(({ method }) => method === "POST")).toBe(false)
  await confirmRotation()
  expect(asked.at(-1)).toEqual({ path: CONNECT_ROTATE_PATH, method: "POST", token: "Bearer token" })
  expect(container.querySelector('[data-testid="connect-url"]')?.textContent).toBe(`https://${ROTATED_HOST}`)
  expect(container.querySelector('[data-testid="connect-rotation-pending"]')).toBeNull()
  expect(opened).toEqual([])
})

test("a page at the old address says it moves, then opens the sign-in link at the new one", async () => {
  const { store, fake, opened } = server({ ...ONLINE, host: PAGE_HOST })
  fake.rotated = { ...ONLINE, host: ROTATED_HOST, sign_in_url: SIGN_IN_URL }
  await mount(store)
  await click(ROTATE_LABEL, await details())
  expect(document.querySelector('[role="alertdialog"]')?.textContent).toContain(ROTATE_HERE)
  await act(async () => (document.querySelector('[data-testid="confirm-rotate-connect"]') as HTMLElement).click())
  expect(opened).toEqual([SIGN_IN_URL])
  expect(store.getState().connectStatus).toEqual({ ...ONLINE, host: ROTATED_HOST })
})

test("a rotation still opens its sign-in link after the section closed", async () => {
  const { store, fake, opened } = server({ ...ONLINE, host: PAGE_HOST })
  fake.rotated = { ...ONLINE, host: ROTATED_HOST, sign_in_url: SIGN_IN_URL }
  let release!: () => void
  fake.rotationGate = new Promise((resolve) => { release = resolve })
  await mount(store)
  await confirmRotation()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  await act(async () => release())
  expect(opened).toEqual([SIGN_IN_URL])
})

test.each([
  ["plain HTTP", `http://${ROTATED_HOST}/#code=one-time`],
  ["another host", "https://elsewhere.example.test/#code=one-time"],
])("a sign-in link over %s is never opened", async (_, link) => {
  const { store, fake, opened } = server({ ...ONLINE, host: PAGE_HOST })
  fake.rotated = { ...ONLINE, host: ROTATED_HOST, sign_in_url: link }
  await mount(store)
  await confirmRotation()
  expect(opened).toEqual([])
})

test.each([
  ["waits for the relay", null],
  ["lost the relay's answer", 502],
])("a page at the old address whose rotation %s rereads the status and warns it loses this address", async (_, failure) => {
  const pending: ConnectStatus = { ...ONLINE, host: PAGE_HOST, rotation_pending: ROTATION_LIMIT }
  const { store, fake, asked, opened } = server({ ...ONLINE, host: PAGE_HOST })
  fake.rotated = pending
  if (failure) {
    fake.rotationRefusal = REFUSED
    fake.rotationFailure = failure
    fake.status = pending
  }
  const container = await mount(store)
  await confirmRotation()
  expect(asked.slice(-2).map(({ path, method }) => `${method} ${path}`)).toEqual([`POST ${CONNECT_ROTATE_PATH}`, `GET ${CONNECT_PATH}`])
  expect(container.querySelector('[data-testid="connect-rotation-here"]')?.textContent).toBe(ROTATION_PENDING_HERE)
  expect(opened).toEqual([])
})

test.each<[string, ConnectStatus, boolean]>([
  ["finished without a sign-in link", { ...ONLINE, host: ROTATED_HOST }, true],
  ["finished with a sign-in link", { ...ONLINE, host: ROTATED_HOST, sign_in_url: SIGN_IN_URL }, false],
  ["waits for the relay", { ...ONLINE, host: PAGE_HOST, rotation_pending: ROTATION_LIMIT }, false],
])("a page at the old address whose rotation %s warns only once it lost this address", async (_, rotated, warned) => {
  const { store, fake } = server({ ...ONLINE, host: PAGE_HOST })
  fake.rotated = rotated
  const container = await mount(store)
  await confirmRotation()
  expect(container.querySelector('[data-testid="connect-rotated-away"]')?.textContent).toBe(warned ? ROTATED_AWAY : undefined)
})

test("a page at the old address whose rotation failed with the server out of reach after warns it may have lost this address", async () => {
  let reads = 0
  const { store, fake } = server({ ...ONLINE, host: PAGE_HOST }, async () => ++reads === 1 ? Response.json(fake.status) : new Response(REFUSED, { status: 502 }))
  fake.rotationRefusal = REFUSED
  fake.rotationFailure = 502
  const container = await mount(store)
  await confirmRotation()
  expect(reads).toBe(2)
  expect(container.querySelector('[data-testid="connect-rotated-away"]')?.textContent).toBe(MAYBE_ROTATED_AWAY)
})

test("a page elsewhere whose rotation finished gets no warning that it lost the address", async () => {
  const { store } = server(ONLINE)
  const container = await mount(store)
  await confirmRotation()
  expect(container.querySelector('[data-testid="connect-rotated-away"]')).toBeNull()
})

test("a rotation the relay refused says so", async () => {
  const { store } = server({ ...ONLINE, rotation_refused: ROTATION_REFUSED })
  const container = await mount(store)
  expect(container.querySelector('[data-testid="connect-rotation-refused"]')?.textContent).toBe(ROTATION_REFUSED)
})

test("a page elsewhere gets no warning that it loses the connect address", async () => {
  const { store, fake, asked } = server(ONLINE)
  fake.rotated = { ...ONLINE, rotation_pending: ROTATION_LIMIT }
  const container = await mount(store)
  await confirmRotation()
  expect(asked.at(-1)?.path).toBe(CONNECT_ROTATE_PATH)
  expect(container.querySelector('[data-testid="connect-rotation-pending"]')).not.toBeNull()
  expect(container.querySelector('[data-testid="connect-rotation-here"]')).toBeNull()
})

test("a rotation past the relay's limit keeps the current address and says why", async () => {
  const { store, fake } = server(ONLINE)
  fake.rotated = { ...ONLINE, rotation_pending: ROTATION_LIMIT }
  const container = await mount(store)
  await confirmRotation()
  expect(container.querySelector('[data-testid="connect-url"]')?.textContent).toBe(`https://${HOST}`)
  expect(container.querySelector('[data-testid="connect-rotation-pending"]')?.textContent).toBe(`${ROTATION_PENDING_LABEL} ${ROTATION_LIMIT}`)
})

test("a rotation shows its progress and blocks other actions until it ends", async () => {
  const { store, fake } = server(ONLINE)
  let release!: () => void
  fake.rotationGate = new Promise((resolve) => { release = resolve })
  await mount(store)
  await confirmRotation()
  const dialog = document.querySelector('[data-testid="connect-details"]')!
  for (const label of [ROTATING_LABEL, "Disable", "Forget"]) expect(button(label, dialog)?.disabled).toBe(true)
  await act(async () => release())
  expect(store.getState().connectBusy).toBeNull()
  expect(button(ROTATE_LABEL, dialog)?.disabled).toBe(false)
})

test("a refused rotation shows the server's reason and keeps the address", async () => {
  const { store, fake } = server(ONLINE)
  fake.rotationRefusal = ROTATION_OFF
  const container = await mount(store)
  await confirmRotation()
  expect(container.querySelector('[role="alert"]')?.textContent).toBe(ROTATION_OFF)
  expect(store.getState().connectStatus?.host).toBe(HOST)
  expect(store.getState().connectBusy).toBeNull()
})

test.each<[string, ConnectStatus]>([
  ["off", { ...ONLINE, state: "off" }],
  ["without an address", { ...ONLINE, host: null, label_pending: true }],
  ["suspended", { ...ONLINE, suspended: SUSPENSION }],
])("connect %s offers no rotation", async (_, status) => {
  const { store } = server(status)
  await mount(store)
  if (!status.suspended) await details()
  expect(button(ROTATE_LABEL)).toBeUndefined()
})

test.each<[string, Partial<ConnectStatus>, string | null]>([
  ["online", {}, null],
  ["waiting for its certificate", { certificate_valid_until: null }, WAITING_FOR_CERTIFICATE],
  ["reconnecting its tunnel", { state: "connecting" }, WAITING_FOR_TUNNEL],
  ["with a foreign certificate", { transparency: { checked_at: null, error: null, overflow: null, foreign: [FOREIGN], omitted: 0 } }, FOREIGN_HOLD],
])("an address %s opens in a new tab only once browsers can open it", async (_, fields, hold) => {
  const { store } = server({ ...ONLINE, certificate_valid_until: Date.now() + CAP_DURATION, ...fields })
  const container = await mount(store)
  const address = container.querySelector('[data-testid="connect-url"]')!
  expect(address.textContent).toBe(`https://${HOST}`)
  const link = address.closest("a")
  if (hold === null) {
    expect(link?.getAttribute("href")).toBe(`https://${HOST}`)
    expect(link?.getAttribute("target")).toBe("_blank")
    expect(link?.getAttribute("rel")).toBe("noreferrer")
  } else expect(link).toBeNull()
  expect(container.querySelector('[data-testid="connect-url-hold"]')?.textContent ?? null).toBe(hold)
  expect(container.querySelector('[data-testid="copy-connect-url"]') === null).toBe(hold === FOREIGN_HOLD)
})

test("the copy button copies the address and nothing else", async () => {
  const copied: string[] = []
  const clipboard = Object.getOwnPropertyDescriptor(navigator, "clipboard")
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText: async (text: string) => void copied.push(text) } })
  try {
    const { store } = server(ONLINE)
    const container = await mount(store)
    await act(async () => (container.querySelector('[data-testid="copy-connect-url"]') as HTMLElement).click())
    expect(copied).toEqual([`https://${HOST}`])
  } finally {
    if (clipboard) Object.defineProperty(navigator, "clipboard", clipboard)
    else delete (navigator as { clipboard?: Clipboard }).clipboard
  }
})

test("the status is read more often while connect comes up", async () => {
  const intervals: number[] = []
  const setInterval = window.setInterval
  window.setInterval = ((_: TimerHandler, timeout?: number) => intervals.push(timeout ?? 0)) as typeof window.setInterval
  try {
    const { store, fake } = server({ ...OFF, state: "registering" })
    await mount(store)
    expect(intervals.at(-1)).toBe(STARTING_REFRESH_MS)
    fake.status = { ...ONLINE, certificate_valid_until: Date.now() + CAP_DURATION }
    await act(async () => store.getState().refreshConnect())
    expect(intervals.at(-1)).toBe(REFRESH_MS)
  } finally {
    window.setInterval = setInterval
  }
})

test("each step shows its state, in the card while connect comes up and in the details", async () => {
  const { store } = server({ ...ONLINE, certificate_valid_until: null })
  const container = await mount(store)
  const states = (parent: ParentNode) => [...parent.querySelectorAll("[data-step]")].map((step) => `${step.getAttribute("data-step")}:${step.getAttribute("data-state")}`)
  const expected = ["register:done", "tunnel:done", "address:done", "certificate:active", "online:pending"]
  expect(states(container.querySelector('[data-testid="connect-progress"]')!)).toEqual(expected)
  expect(container.querySelector('[data-testid="connect-current-step"]')?.textContent).toBe(STEP_LABELS.certificate)
  const steps = (await details()).querySelector('[data-testid="connect-steps"]')!
  expect(states(steps)).toEqual(expected)
  expect(steps.textContent).toContain(`${STEP_LABELS.certificate}: ${STEP_STATES.active}`)
})

test("an online card shows no steps", async () => {
  const { store } = server({ ...ONLINE, certificate_valid_until: Date.now() + CAP_DURATION })
  const container = await mount(store)
  expect(container.querySelector('[data-testid="connect-status"]')?.textContent).toBe("Online")
  expect(container.querySelector('[data-testid="connect-progress"]')).toBeNull()
})
