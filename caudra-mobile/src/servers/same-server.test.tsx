import { beforeEach, expect, jest, test } from "@jest/globals"
import { act, render } from "@testing-library/react-native"
import { router } from "expo-router"

import { outboxText, type OutboxEntry } from "@/chat/outbox"
import { devicePath } from "@/devices/api"
import type { Send } from "@/lib/api"
import { NOTIFICATIONS_PATH } from "@/push/policy"
import { OUTBOX_UNSAVED } from "@/store/chat-runtime"
import { DEVICE_TOKEN } from "@/store/shell"
import { SETTINGS_ROUTE } from "~/navigation/routes"
import type { ConnectionDeps, ServerConnection } from "~/servers/connection"
import { MERGED, NOT_SIGNED_OUT, PAIRED_AGAIN } from "~/servers/merge"
import { nativeNotifier } from "~/servers/notifier"
import { ServersProvider, useServers, type Servers } from "~/servers/provider"
import { loadRegistry, type Registry, type ServerRecord } from "~/servers/registry"
import { serverFiles } from "~/servers/server-files"
import { PAIRING, SIGNED_IN_AT } from "~/servers/trust"
import { quietStore } from "~/test/quiet-store"

const HUB = "hub-1"
const TAILNET = "http://100.64.0.1:22837"
const CONNECT = "https://abc.quiet-otter.eu.d.caudra.net"
const LINK = `${CONNECT}/#code=one-time`
const OLD_LINK_HOST = "100.64.0.1:22837"
const OLD_ID = "old"
const OTHER_ID = "other"
const OLD_DEVICE = "old-device"
const NEW_DEVICE = "new-device"
const DRAFTS_KEY = "caudra-composer-drafts-v1"
const SESSION = "s1"
const DRAFT_TEXT = "half a prompt"
const DRAFTS = JSON.stringify({ [SESSION]: { text: DRAFT_TEXT, history: [] } })
const FIRST = "Fix the build."
const SECOND = "Now the tests."
const SERVERS_KEY = "caudra.servers"
const ACTIVE_KEY = "caudra.active"
const STORAGE_PREFIX = "caudra.storage."
const OFFLINE = "Network request failed"
const FULL = "No space left on device"
const NO_SETTINGS = { quiet_hours: null, completions: "sound", sessions: [] }

const mockSecure = new Map<string, string>()
const mockFiles = new Map<string, string>()
const mockHub = { signedOut: [] as string[], answers: true, pairs: true as boolean, full: false }

jest.mock("expo-secure-store", () => ({
  getItemAsync: async (key: string) => mockSecure.get(key) ?? null,
  setItemAsync: async (key: string, value: string) => void mockSecure.set(key, value),
  deleteItemAsync: async (key: string) => void mockSecure.delete(key),
}))
jest.mock("expo-router", () => ({ router: { canDismiss: jest.fn(() => true), dismissAll: jest.fn(), push: jest.fn() } }))
jest.mock("~/servers/notifier", () => ({ nativeNotifier: { message: jest.fn(), error: jest.fn(), undo: jest.fn(), update: jest.fn() } }))
jest.mock("~/servers/server-files", () => {
  const file = (id: string, kind: string) => ({ read: () => mockFiles.get(`${id}/${kind}`) ?? null, write: (text: string) => {
    if (mockHub.full) throw new Error(FULL)
    mockFiles.set(`${id}/${kind}`, text)
  } })
  return {
    serverFiles: (id: string) => ({ outbox: file(id, "outbox"), snapshot: file(id, "snapshot"), wipe: () => void mockFiles.delete(`${id}/outbox`) }),
    sweepPreviews: () => undefined,
    sweepServerFiles: () => undefined,
  }
})
jest.mock("~/push/provider", () => {
  const { createStore: store } = jest.requireActual<typeof import("zustand/vanilla")>("zustand/vanilla")
  return {
    createPushManager: () => ({ registration: () => ({ state: store(() => ({ enabled: null })) }), forget: () => undefined, enable: async () => undefined, followTurn: async () => undefined }),
    PushProvider: ({ children }: { children: unknown }) => children,
  }
})
jest.mock("~/navigation/remember-screen", () => ({ LastScreenOpener: () => null }))
jest.mock("~/servers/connection", () => ({ createConnection: (server: ServerRecord, deps: ConnectionDeps) => mockConnection(server, deps) }))

/** A connection to the one hub in these tests, as the device its storage signs in as. */
function mockConnection(server: ServerRecord, { storage, changed }: ConnectionDeps): ServerConnection {
  const device = () => JSON.parse(storage.getItem(PAIRING) ?? "{}").device as string
  const store = quietStore({ storage, outbox: serverFiles(server.id).outbox })
  store.setState({
    connection: "connecting",
    connect: async () => {
      storage.setItem(DEVICE_TOKEN, "new-token")
      if (mockHub.pairs) storage.setItem(PAIRING, JSON.stringify({ server: HUB, device: NEW_DEVICE, key: "key" }))
      storage.setItem(SIGNED_IN_AT, CONNECT)
      store.setState({ connection: "online" })
      changed({ lastWorking: CONNECT, lastOnline: Date.now() })
    },
  })
  const request: Send = async (path, init) => {
    if (!mockHub.answers) throw new TypeError(OFFLINE)
    if (init?.method === "DELETE") mockHub.signedOut.push(path)
    return Response.json(path === NOTIFICATIONS_PATH ? NO_SETTINGS : {})
  }
  const signOut = async () => {
    if (!mockHub.answers) throw new TypeError(OFFLINE)
    mockHub.signedOut.push(devicePath(device()))
  }
  return { id: server.id, store, request, signOut, wake: async () => undefined, suspend: () => undefined } as unknown as ServerConnection
}

function entry(id: string, url: string, kind: "tailscale" | "connect", lastOnline?: number): ServerRecord {
  return { id, name: new URL(url).host, addresses: [{ kind, url }], lastWorking: url, ...(lastOnline !== undefined && { lastOnline }) }
}

function keep(server: ServerRecord, items: Record<string, string>) {
  const servers: ServerRecord[] = JSON.parse(mockSecure.get(SERVERS_KEY) ?? "[]")
  mockSecure.set(SERVERS_KEY, JSON.stringify([...servers, server]))
  mockSecure.set(`${STORAGE_PREFIX}${server.id}`, JSON.stringify(items))
}

function held(promptId: string, text: string): OutboxEntry {
  return { sessionId: SESSION, promptId, messageId: `m-${promptId}`, text, content: [{ type: "text", text }], draft: { text, attachments: [] }, createdAt: 0, sentOn: null }
}

function pairedWith(device: string, signedInAt: string, extra: Record<string, string> = {}) {
  return { [DEVICE_TOKEN]: `${device}-token`, [PAIRING]: JSON.stringify({ server: HUB, device, key: "key" }), [SIGNED_IN_AT]: signedInAt, ...extra }
}

let servers: Servers

function Probe() {
  servers = useServers()
  return null
}

async function provide(active: string): Promise<Registry> {
  mockSecure.set(ACTIVE_KEY, active)
  const registry = await loadRegistry()
  await render(<ServersProvider registry={registry}><Probe /></ServersProvider>)
  return registry
}

function shown(registry: Registry) {
  return registry.state.getState()
}

beforeEach(() => {
  mockSecure.clear()
  mockFiles.clear()
  Object.assign(mockHub, { signedOut: [], answers: true, pairs: true, full: false })
  jest.mocked(nativeNotifier.message).mockClear()
  jest.mocked(nativeNotifier.error).mockClear()
  jest.mocked(router.dismissAll).mockClear()
  jest.mocked(router.push).mockClear()
})

test("pairing a known server at a new address leaves one entry, signs the old device out and keeps both addresses", async () => {
  keep(entry(OLD_ID, TAILNET, "tailscale"), pairedWith(OLD_DEVICE, TAILNET, { [DRAFTS_KEY]: DRAFTS }))
  const registry = await provide(OLD_ID)

  await act(() => servers.pair(LINK))

  const { servers: listed, activeId } = shown(registry)
  expect(listed).toHaveLength(1)
  const [merged] = listed
  expect(merged!.id).not.toBe(OLD_ID)
  expect(merged!.addresses).toEqual([{ kind: "connect", url: CONNECT }, { kind: "tailscale", url: TAILNET }])
  expect(merged!.lastWorking).toBe(CONNECT)
  expect(activeId).toBe(merged!.id)
  expect(mockHub.signedOut).toEqual([devicePath(OLD_DEVICE)])
  const storage = registry.storageFor(merged!.id)
  expect(storage.getItem(DRAFTS_KEY)).toBe(DRAFTS)
  expect(JSON.parse(storage.getItem(PAIRING)!).device).toBe(NEW_DEVICE)
  expect(router.dismissAll).toHaveBeenCalled()
  expect(nativeNotifier.message).toHaveBeenCalledWith(PAIRED_AGAIN)
})

test("when the old device cannot be signed out, pairing still leaves one entry and says so", async () => {
  keep(entry(OLD_ID, TAILNET, "tailscale"), pairedWith(OLD_DEVICE, TAILNET))
  const registry = await provide(OLD_ID)
  await act(async () => {
    const paired = servers.pair(LINK)
    mockHub.answers = false
    await paired
  })

  expect(shown(registry).servers).toHaveLength(1)
  expect(shown(registry).servers[0]!.id).not.toBe(OLD_ID)
  expect(mockHub.signedOut).toEqual([])
  expect(nativeNotifier.message).toHaveBeenCalledWith(`${PAIRED_AGAIN} ${NOT_SIGNED_OUT}`)
})

test("a server that names no hub keeps the host name rule and signs nothing out", async () => {
  mockHub.pairs = false
  keep(entry(OLD_ID, TAILNET, "tailscale"), { [DEVICE_TOKEN]: "old-token" })
  keep(entry(OTHER_ID, CONNECT, "connect"), { [DEVICE_TOKEN]: "other-token" })
  const registry = await provide(OLD_ID)

  await act(() => servers.pair(LINK))

  const listed = shown(registry).servers.map(({ id, name }) => [id, name])
  expect(listed).toHaveLength(2)
  expect(listed[0]).toEqual([OLD_ID, OLD_LINK_HOST])
  expect(listed.some(([id]) => id === OTHER_ID)).toBe(false)
  expect(mockHub.signedOut).toEqual([])
  expect(nativeNotifier.message).not.toHaveBeenCalled()
})

test.each([
  ["the one reached last", 1, 2, OTHER_ID],
  ["the one signed in at the connect address when neither was reached", undefined, undefined, OTHER_ID],
  ["the one reached last, though the other is on the connect address", 2, 1, OLD_ID],
])("merging keeps %s and keeps the server shown on it", async (_, oldOnline, otherOnline, kept) => {
  keep(entry(OLD_ID, TAILNET, "tailscale", oldOnline), pairedWith(OLD_DEVICE, TAILNET))
  keep(entry(OTHER_ID, CONNECT, "connect", otherOnline), pairedWith(NEW_DEVICE, CONNECT))
  const dropped = kept === OLD_ID ? OTHER_ID : OLD_ID
  const registry = await provide(dropped)

  await act(() => servers.merge([OLD_ID, OTHER_ID]))

  const { servers: listed, activeId } = shown(registry)
  expect(listed.map(({ id }) => id)).toEqual([kept])
  expect(listed[0]!.addresses.map(({ url }) => url).toSorted()).toEqual([CONNECT, TAILNET].toSorted())
  expect(activeId).toBe(kept)
  expect(mockHub.signedOut).toEqual([devicePath(dropped === OLD_ID ? OLD_DEVICE : NEW_DEVICE)])
  expect(router.dismissAll).toHaveBeenCalled()
  expect(router.push).toHaveBeenCalledWith(SETTINGS_ROUTE)
  expect(nativeNotifier.message).toHaveBeenCalledWith(MERGED)
})

test("merging away an entry not shown leaves the screens open", async () => {
  keep(entry(OLD_ID, TAILNET, "tailscale"), pairedWith(OLD_DEVICE, TAILNET))
  keep(entry(OTHER_ID, CONNECT, "connect"), pairedWith(NEW_DEVICE, CONNECT))
  const registry = await provide(OTHER_ID)

  await act(() => servers.merge([OLD_ID, OTHER_ID]))

  expect(shown(registry).activeId).toBe(OTHER_ID)
  expect(router.dismissAll).not.toHaveBeenCalled()
})

test("merging keeps the prompts the dropped entry waits to send, each once, and its drafts, while the shown screens stay open", async () => {
  keep(entry(OLD_ID, TAILNET, "tailscale"), pairedWith(OLD_DEVICE, TAILNET, { [DRAFTS_KEY]: DRAFTS }))
  keep(entry(OTHER_ID, CONNECT, "connect", 1), pairedWith(NEW_DEVICE, CONNECT))
  mockFiles.set(`${OLD_ID}/outbox`, outboxText([held("p1", FIRST), held("p2", SECOND)]))
  mockFiles.set(`${OTHER_ID}/outbox`, outboxText([held("p1", FIRST)]))
  const registry = await provide(OTHER_ID)
  const store = servers.connectionFor(OTHER_ID)!.store

  await act(() => servers.merge([OLD_ID, OTHER_ID]))

  expect(shown(registry).servers.map(({ id }) => id)).toEqual([OTHER_ID])
  expect(servers.connectionFor(OTHER_ID)!.store).toBe(store)
  expect(store.getState().outbox.map(({ messageId }) => messageId)).toEqual(["m-p1", "m-p2"])
  expect(store.getState().drafts[SESSION]!.text).toBe(DRAFT_TEXT)
  expect(JSON.parse(mockFiles.get(`${OTHER_ID}/outbox`)!).prompts.map(({ messageId }: OutboxEntry) => messageId)).toEqual(["m-p1", "m-p2"])
  expect(router.dismissAll).not.toHaveBeenCalled()
  expect(nativeNotifier.message).toHaveBeenCalledWith(MERGED)
})

test("a merge the device cannot save the waiting prompts for changes nothing and says so", async () => {
  keep(entry(OLD_ID, TAILNET, "tailscale"), pairedWith(OLD_DEVICE, TAILNET))
  keep(entry(OTHER_ID, CONNECT, "connect", 1), pairedWith(NEW_DEVICE, CONNECT))
  mockFiles.set(`${OLD_ID}/outbox`, outboxText([held("p1", FIRST)]))
  const registry = await provide(OTHER_ID)
  mockHub.full = true

  const warning = jest.spyOn(console, "warn").mockImplementation(() => {})
  try {
    await act(() => servers.merge([OLD_ID, OTHER_ID]))
    expect(warning.mock.calls).toEqual([["Caudra could not save the prompts waiting to be sent", new Error(FULL)]])
  } finally {
    warning.mockRestore()
  }

  expect(shown(registry).servers.map(({ id }) => id)).toEqual([OLD_ID, OTHER_ID])
  expect(mockHub.signedOut).toEqual([])
  expect(mockFiles.get(`${OLD_ID}/outbox`)).toBe(outboxText([held("p1", FIRST)]))
  expect(nativeNotifier.error).toHaveBeenCalledWith(OUTBOX_UNSAVED)
})
