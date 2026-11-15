import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { CONNECT_DISABLE_PATH, CONNECT_PATH, type ConnectStatus } from "@/connect/api"
import { ConnectSection, CONNECT_UNAVAILABLE, connectLabel } from "@/connect/connect-section"
import { createAppStore, DEVICE_TOKEN, StoreContext } from "@/store"

const HOST = "device.example.test"
const NOW = Date.UTC(2026, 10, 15)
const REFUSED = "The relay refused this request"
const OFF: ConnectStatus = { state: "off", host: null, relay: "https://relay.example.test", certificate_valid_until: null, tunnel_error: null, certificate_error: null }
const ONLINE: ConnectStatus = { ...OFF, state: "online", host: HOST, certificate_valid_until: NOW + 60_000 }
const mounted: Root[] = []
globalThis.IS_REACT_ACT_ENVIRONMENT = true

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function server(initial = OFF, readStatus?: () => Promise<Response>) {
  const asked: { path: string; method: string; token: string | null }[] = []
  const fake = {
    status: initial,
    refusal: false,
    fetch: async (path: string, init?: RequestInit) => {
      if (!path.startsWith(CONNECT_PATH)) return new Promise<Response>(() => undefined)
      const method = init?.method ?? "GET"
      asked.push({ path, method, token: new Headers(init?.headers).get("Authorization") })
      if (method === "GET" && readStatus) return readStatus()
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
  return { fake, store, asked }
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
  [{ state: "registering" }, "Connecting"],
  [{ state: "connecting" }, "Connecting"],
  [{ state: "online" }, "Waiting for certificate"],
  [{ state: "online", certificate_valid_until: NOW }, "Waiting for certificate"],
  [{ state: "online", certificate_valid_until: NOW + 1 }, "Online"],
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
