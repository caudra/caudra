import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { CAP_NOTICE, CONNECT_DISABLE_PATH, CONNECT_PATH, LABEL_PENDING, LABEL_PENDING_STATUS, SUSPENDED_CONNECT, SUSPENDED_LABEL, connectApi, connectChangeSchema, type ConnectStatus } from "@/connect/api"
import { ConnectSection, CONNECT_UNAVAILABLE, connectLabel } from "@/connect/connect-section"
import { createAppStore, DEVICE_TOKEN, StoreContext } from "@/store"

const HOST = "k7q2mz4xnv5r3tbw6hjd2cpgea.device.eu.d.example.test"
const NOW = Date.UTC(2026, 10, 15)
const REFUSED = "The relay refused this request"
const STALE = "The connect device changed since confirmation. Refresh its status and confirm the move again."
const OFF: ConnectStatus = { state: "off", hosted: true, device_id: null, device_location: null, move_required: false, host: null, relay: null, location: null, location_auto: true, certificate_valid_until: null, tunnel_error: null, certificate_error: null, suspended: null, client_networks_capped_until: null, label_pending: false }
const ONLINE: ConnectStatus = { ...OFF, state: "online", host: HOST, certificate_valid_until: NOW + 60_000 }
const mounted: Root[] = []
const CONTACT = "abuse@caudra.ai"
const SUSPENSION = { reason: "phishing", reason_label: "phishing", contact: CONTACT, message: REFUSED, time: NOW }
const CAP_DURATION = 60_000
globalThis.IS_REACT_ACT_ENVIRONMENT = true

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function server(initial = OFF, readStatus?: () => Promise<Response>) {
  const asked: { path: string; method: string; token: string | null }[] = []
  const bodies: unknown[] = []
  const fake = {
    status: initial,
    refusal: false,
    staleOnce: null as ConnectStatus | null,
    suspendOnce: false,
    fetch: async (path: string, init?: RequestInit) => {
      if (!path.startsWith(CONNECT_PATH)) return new Promise<Response>(() => undefined)
      const method = init?.method ?? "GET"
      asked.push({ path, method, token: new Headers(init?.headers).get("Authorization") })
      if (init?.body) bodies.push(JSON.parse(String(init.body)))
      if (method === "GET" && readStatus) return readStatus()
      if (method === "POST" && fake.suspendOnce) {
        fake.suspendOnce = false
        fake.status = { ...OFF, suspended: SUSPENSION }
        return new Response(SUSPENDED_CONNECT, { status: 409 })
      }
      if (method === "POST" && fake.staleOnce) {
        fake.status = fake.staleOnce
        fake.staleOnce = null
        return new Response(STALE, { status: 409 })
      }
      if (fake.refusal) return new Response(REFUSED, { status: 502 })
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
  })
  return { fake, store, asked, bodies }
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
