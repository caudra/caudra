import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { CAP_NOTICE, CONNECT_DISABLE_PATH, CONNECT_PATH, CONNECT_ROTATE_PATH, FLOODED_LOG, FOREIGN_CERTIFICATE, HTTP3_STATES, LABEL_PENDING, LABEL_PENDING_STATUS, MAYBE_ROTATED_AWAY, MORE_FOREIGN, MOVED_REFUSAL, ROTATE_HERE, ROTATE_LABEL, ROTATED_AWAY, ROTATING_LABEL, ROTATION_PENDING_HERE, ROTATION_PENDING_LABEL, SUSPENDED_CONNECT, SUSPENDED_LABEL, TRANSPARENCY_CHECKED, TRANSPARENCY_UNKNOWN, TRUST_MODEL_URL, TUNNEL_TRANSPORTS, connectApi, connectChangeSchema, connectStatusSchema, type ConnectStatus } from "@/connect/api"
import { ConnectSection, CONNECT_UNAVAILABLE, connectLabel } from "#web/connect/connect-section"
import { createAppStore, DEVICE_TOKEN, StoreContext } from "@/store"

const HOST = "k7q2mz4xnv5r3tbw6hjd2cpgea.device.eu.d.example.test"
const ROTATED_HOST = "q3v7xk2mnd4rw5tbj6hc2pegaa.device.eu.d.example.test"
const PAGE_HOST = "p5w2nk7xmd3rv4tbq6hj2cgeaa.device.eu.d.example.test"
const ROTATION_REFUSED = "The relay refused the new address: relay answered 400 (InvalidRequest): malformed. Rotate again."
const SIGN_IN_URL = `https://${ROTATED_HOST}/#code=one-time`
const ROTATION_LIMIT = "The relay takes no more address changes today. The current address keeps working, and this server tries again later."
const ROTATION_OFF = "caudra connect is off. Turn it on with caudra connect before you rotate its address."
const NOW = Date.UTC(2026, 10, 15)
const REFUSED = "The relay refused this request"
const STALE = "The connect device changed since confirmation. Refresh its status and confirm the move again."
const BUSY = "caudra connect is busy with another change. Try again in a moment."
const OFF: ConnectStatus = { state: "off", hosted: true, device_id: null, device_location: null, move_required: false, host: null, relay: null, location: null, location_auto: true, certificate_valid_until: null, tunnel_error: null, certificate_error: null, suspended: null, client_networks_capped_until: null, label_pending: false, rotation_pending: null, rotation_refused: null, tunnel_transport: null, http3: null, transparency: { checked_at: null, error: null, overflow: null, foreign: [], omitted: 0 } }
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
  await act(async () => root.render(<StoreContext.Provider value={store}><ConnectSection /></StoreContext.Provider>))
  return container
}

async function click(label: string, parent: ParentNode = document) {
  const button = [...parent.querySelectorAll("button")].find((button) => button.textContent === label)!
  await act(async () => button.click())
}

test.each<[Partial<ConnectStatus>, string]>([
  [{ state: "unavailable" }, "Off"],
  [{ state: "off" }, "Off"],
  [{ state: "registering" }, "Registering"],
  [{ suspended: SUSPENSION }, SUSPENDED_LABEL],
  [{ state: "connecting" }, "Connecting"],
  [{ state: "online" }, "Waiting for certificate"],
  [{ state: "online", certificate_valid_until: NOW }, "Waiting for certificate"],
  [{ state: "online", certificate_valid_until: NOW + 1 }, "Online"],
  [{ state: "online", label_pending: true }, LABEL_PENDING_STATUS],
  [{ state: "connecting", label_pending: true }, LABEL_PENDING_STATUS],
  [{ state: "online", tunnel_error: REFUSED }, "Error"],
  [{ state: "online", certificate_error: REFUSED }, "Error"],
  [{ state: "off", tunnel_error: REFUSED }, "Off"],
])("connect status %j reads %s", (status, label) => {
  expect(connectLabel({ ...OFF, ...status }, NOW)).toBe(label)
})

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
  await click("Enable", container)
  expect(asked.some(({ method }) => method === "POST")).toBe(false)
  await click("Forget", container)
  await act(async () => (document.querySelector('[data-testid="confirm-forget-connect"]') as HTMLElement).click())
  expect(store.getState().connectStatus?.suspended).toBeNull()
  await click("Enable", container)
  expect(asked.some(({ method }) => method === "POST")).toBe(true)
})

test.each([true, false])("a network cap notice is shown only before it expires: %s", async (future) => {
  const until = Date.now() + (future ? CAP_DURATION : -CAP_DURATION)
  const { store } = server({ ...ONLINE, client_networks_capped_until: until })
  const container = await mount(store)
  expect(container.textContent?.includes(CAP_NOTICE)).toBe(future)
})

test.each<[Partial<ConnectStatus>, string | null]>([
  [{ tunnel_transport: "quic", http3: "on" }, `Tunnel: ${TUNNEL_TRANSPORTS.quic}. HTTP/3: ${HTTP3_STATES.on}.`],
  [{ tunnel_transport: "websocket", http3: "relay_without_udp" }, `Tunnel: ${TUNNEL_TRANSPORTS.websocket}. HTTP/3: ${HTTP3_STATES.relay_without_udp}.`],
  [{}, null],
])("an online tunnel says what carries it and whether HTTP/3 is on: %j", async (fields, line) => {
  const { store } = server({ ...ONLINE, ...fields })
  const container = await mount(store)
  expect(container.querySelector("[data-testid=connect-transport]")?.textContent ?? null).toBe(line)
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
  const line = container.querySelector('[data-testid="connect-transparency"]')?.textContent ?? null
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
  expect(container.querySelector('[data-testid="connect-transparency"]')?.textContent).toContain(TRANSPARENCY_CHECKED)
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
  await click("Disable", container)
  expect(store.getState().connectStatus?.state).toBe("off")
  expect(store.getState().connectStatus?.host).toBe(HOST)
  await click("Forget", container)
  expect(asked.some(({ method }) => method === "DELETE")).toBe(false)
  await click("Cancel")
  expect(asked.some(({ method }) => method === "DELETE")).toBe(false)
  await click("Forget", container)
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
  const container = await mount(store)
  expect(container.querySelector('[aria-label="Location"]')?.textContent).toContain("Closest (automatic)")
  expect(container.querySelector('[data-testid="connect-location"]')?.textContent).toBe(`${location.name} · chosen automatically`)
})

test("a self-hosted relay has no hosted location select", async () => {
  const { store } = server({ ...ONLINE, hosted: false, location_auto: false, relay: "https://relay.example.test" })
  const container = await mount(store)
  expect(container.querySelector('[aria-label="Location"]')).toBeNull()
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
  expect(container.querySelector('[aria-label="Location"]')).not.toBeNull()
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

async function confirmRotation(container: HTMLElement) {
  await click(ROTATE_LABEL, container)
  await act(async () => (document.querySelector('[data-testid="confirm-rotate-connect"]') as HTMLElement).click())
}

test("rotating asks first, then shows the new address", async () => {
  const { store, asked, opened } = server(ONLINE)
  const container = await mount(store)
  await click(ROTATE_LABEL, container)
  const dialog = document.querySelector('[role="alertdialog"]')?.textContent
  expect(dialog).toContain(`https://${HOST}`)
  expect(dialog).not.toContain(ROTATE_HERE)
  await click("Cancel")
  expect(asked.some(({ method }) => method === "POST")).toBe(false)
  await confirmRotation(container)
  expect(asked.at(-1)).toEqual({ path: CONNECT_ROTATE_PATH, method: "POST", token: "Bearer token" })
  expect(container.querySelector('[data-testid="connect-url"]')?.textContent).toBe(`https://${ROTATED_HOST}`)
  expect(container.querySelector('[data-testid="connect-rotation-pending"]')).toBeNull()
  expect(opened).toEqual([])
})

test("a page at the old address says it moves, then opens the sign-in link at the new one", async () => {
  const { store, fake, opened } = server({ ...ONLINE, host: PAGE_HOST })
  fake.rotated = { ...ONLINE, host: ROTATED_HOST, sign_in_url: SIGN_IN_URL }
  const container = await mount(store)
  await click(ROTATE_LABEL, container)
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
  const container = await mount(store)
  await confirmRotation(container)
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
  const container = await mount(store)
  await confirmRotation(container)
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
  await confirmRotation(container)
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
  await confirmRotation(container)
  expect(container.querySelector('[data-testid="connect-rotated-away"]')?.textContent).toBe(warned ? ROTATED_AWAY : undefined)
})

test("a page at the old address whose rotation failed with the server out of reach after warns it may have lost this address", async () => {
  let reads = 0
  const { store, fake } = server({ ...ONLINE, host: PAGE_HOST }, async () => ++reads === 1 ? Response.json(fake.status) : new Response(REFUSED, { status: 502 }))
  fake.rotationRefusal = REFUSED
  fake.rotationFailure = 502
  const container = await mount(store)
  await confirmRotation(container)
  expect(reads).toBe(2)
  expect(container.querySelector('[data-testid="connect-rotated-away"]')?.textContent).toBe(MAYBE_ROTATED_AWAY)
})

test("a page elsewhere whose rotation finished gets no warning that it lost the address", async () => {
  const { store } = server(ONLINE)
  const container = await mount(store)
  await confirmRotation(container)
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
  await confirmRotation(container)
  expect(asked.at(-1)?.path).toBe(CONNECT_ROTATE_PATH)
  expect(container.querySelector('[data-testid="connect-rotation-pending"]')).not.toBeNull()
  expect(container.querySelector('[data-testid="connect-rotation-here"]')).toBeNull()
})

test("a rotation past the relay's limit keeps the current address and says why", async () => {
  const { store, fake } = server(ONLINE)
  fake.rotated = { ...ONLINE, rotation_pending: ROTATION_LIMIT }
  const container = await mount(store)
  await confirmRotation(container)
  expect(container.querySelector('[data-testid="connect-url"]')?.textContent).toBe(`https://${HOST}`)
  expect(container.querySelector('[data-testid="connect-rotation-pending"]')?.textContent).toBe(`${ROTATION_PENDING_LABEL} ${ROTATION_LIMIT}`)
})

test("a rotation shows its progress and blocks other actions until it ends", async () => {
  const { store, fake } = server(ONLINE)
  let release!: () => void
  fake.rotationGate = new Promise((resolve) => { release = resolve })
  const container = await mount(store)
  await confirmRotation(container)
  const rotating = [...container.querySelectorAll("button")].find((button) => button.textContent === ROTATING_LABEL)
  expect(rotating?.disabled).toBe(true)
  expect([...container.querySelectorAll("button")].every((button) => button.disabled)).toBe(true)
  await act(async () => release())
  expect(store.getState().connectBusy).toBeNull()
  expect([...container.querySelectorAll("button")].some((button) => button.textContent === ROTATE_LABEL)).toBe(true)
})

test("a refused rotation shows the server's reason and keeps the address", async () => {
  const { store, fake } = server(ONLINE)
  fake.rotationRefusal = ROTATION_OFF
  const container = await mount(store)
  await confirmRotation(container)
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
  const container = await mount(store)
  expect([...container.querySelectorAll("button")].some((button) => button.textContent === ROTATE_LABEL)).toBe(false)
})
