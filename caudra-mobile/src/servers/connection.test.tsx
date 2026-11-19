import { beforeEach, expect, jest, test } from "@jest/globals"

import { CONNECTION_NOTES, NoAnswer, OtherServer } from "@/connection/diagnosis"
import { SILENT } from "@/lib/notifier"
import { DEVICE_TOKEN, type TokenStorage } from "@/store/shell"
import { createConnection, type ConnectionDeps } from "~/servers/connection"
import type { ServerRecord } from "~/servers/registry"
import { CHALLENGE_PATH, expectedProof, PAIRING, type Pairing, type Sha256 } from "~/servers/trust"

/** The vector `caudra-serve/src/device_proof.rs` checks its proof against. */
const VECTOR: Pairing = { server: "gYja-j5OURPp6xatEzXR4Q", device: "AAAAAAAAAAAAAAAAAAAAAA", key: "LaWmasF9pRmqPesYucuPqsdaDdHujKyWS43CiPTscb8" }
const HOME_LAN = "http://192.168.1.20:22837"
const TOKEN = "device-token"
const DEVICES_PATH = "/api/devices"
const SERVER: ServerRecord = { id: "server", name: "home", addresses: [{ kind: "direct", url: HOME_LAN }], lastWorking: HOME_LAN }
const OK = 200
const WIFI = "WIFI"
const CELLULAR = "CELLULAR"
const PHONE_IP = "192.168.1.30"
/** How the native client fails to reach an address: its message names the address, which the app never shows. */
const REFUSED_AT_ADDRESS = "fetch failed: java.net.ConnectException: Failed to connect to /192.168.1.20:22837"

const sha256: Sha256 = async (data) => new Uint8Array(await crypto.subtle.digest("SHA-256", data))

type Sent = { url: string; init: RequestInit }
type Answer = () => void

const mockFetch = jest.fn<(url: string, init: RequestInit) => Promise<Response>>()
jest.mock("expo/fetch", () => ({ fetch: (url: string, init: RequestInit) => mockFetch(url, init) }))
jest.mock("expo-crypto", () => ({
  CryptoDigestAlgorithm: { SHA256: "SHA-256" },
  digest: (_algorithm: string, data: Uint8Array<ArrayBuffer>) => crypto.subtle.digest("SHA-256", data),
  getRandomBytes: (bytes: number) => crypto.getRandomValues(new Uint8Array(bytes)),
}))
jest.mock("expo-router", () => ({ router: { navigate: jest.fn() } }))
type MockNetworkState = { type: string; isConnected: boolean }
const mockNetwork = new Set<(state: MockNetworkState) => void>()
jest.mock("expo-network", () => ({
  addNetworkStateListener: (listener: (state: MockNetworkState) => void) => {
    mockNetwork.add(listener)
    return { remove: () => void mockNetwork.delete(listener) }
  },
  getNetworkStateAsync: async () => ({ type: WIFI, isConnected: true }),
  getIpAddressAsync: async () => PHONE_IP,
}))

/** The paired server at `HOME_LAN`: it proves `VECTOR`, lists no devices, answers each challenge only once the test lets it, and nothing else. */
function homeServer() {
  const sent: Sent[] = []
  const held: Answer[] = []
  let answered = 0
  mockFetch.mockImplementation(async (url, init) => {
    sent.push({ url, init })
    const { pathname } = new URL(url)
    if (pathname === DEVICES_PATH) return Response.json([], { status: OK })
    if (pathname !== CHALLENGE_PATH) return new Promise<Response>(() => undefined)
    const { nonce } = JSON.parse(String(init.body)) as { nonce: string }
    const bytes = Uint8Array.from(atob(nonce.replaceAll("-", "+").replaceAll("_", "/") + "="), (char) => char.charCodeAt(0))
    const proof = await expectedProof(sha256, VECTOR, new Headers(init.headers).get("Origin")!, bytes)
    if (answered > 0) answered -= 1
    else await new Promise<void>((resolve) => held.push(resolve))
    return Response.json({ proof })
  })
  const tokensSeen = () => sent.filter(({ init }) => new Headers(init.headers).has("Authorization")).map(({ url }) => new URL(url).pathname)
  const answer = () => {
    const next = held.shift()
    if (next === undefined) answered += 1
    else next()
  }
  const challenges = () => sent.filter(({ url }) => new URL(url).pathname === CHALLENGE_PATH).length
  return { sent, tokensSeen, answer, challenges }
}

function memoryStorage(entries: Record<string, string>): TokenStorage {
  const items = new Map(Object.entries(entries))
  return { getItem: (key) => items.get(key) ?? null, setItem: (key, value) => void items.set(key, value), removeItem: (key) => void items.delete(key) }
}

function connect(pairingSignal?: AbortSignal) {
  const storage = memoryStorage({ [DEVICE_TOKEN]: TOKEN, [PAIRING]: JSON.stringify(VECTOR) })
  const quiet = { read: () => null, write: () => undefined }
  const deps: ConnectionDeps = {
    storage,
    notify: SILENT,
    changed: () => undefined,
    files: { outbox: quiet, snapshot: quiet, wipe: () => undefined },
    followTurn: async () => undefined,
    ...(pairingSignal && { pairingSignal }),
  }
  return createConnection(SERVER, deps)
}

/** Lets every settled promise run its callbacks. */
async function settle() {
  for (let turn = 0; turn < 20; turn += 1) await Promise.resolve()
}

/** Lets timers and the platform's digests run until `ready` holds, a bounded number of turns. */
async function until(ready: () => boolean) {
  for (let turn = 0; turn < 50 && !ready(); turn += 1) await new Promise((resolve) => setTimeout(resolve, 0))
}

beforeEach(() => {
  mockFetch.mockReset()
})

test("a request proves the address first, and the image access appears only once it has", async () => {
  const server = homeServer()
  const connection = connect()

  const listing = connection.request(DEVICES_PATH)
  await settle()
  expect([connection.media.getState(), server.tokensSeen()]).toEqual([null, []])

  server.answer()
  await listing

  expect(connection.media.getState()?.origin).toBe(HOME_LAN)
  expect(server.tokensSeen()).toEqual([DEVICES_PATH])
})

test("going to the background forgets the proof and the image access at once, and holds requests", async () => {
  const server = homeServer()
  const connection = connect()
  const proving = connection.request(DEVICES_PATH)
  await settle()
  server.answer()
  await proving

  connection.suspend()
  const held = new AbortController()
  const listing = connection.request(DEVICES_PATH, { signal: held.signal })
  held.abort()

  expect(connection.media.getState()).toBeNull()
  await expect(listing).rejects.toBeDefined()
  expect(server.tokensSeen()).toEqual([DEVICES_PATH])
})

test("a proof that arrives after the app went to the background lets no token through", async () => {
  const server = homeServer()
  const connection = connect()

  const listing = connection.request(DEVICES_PATH)
  await settle()
  connection.suspend()
  server.answer()

  await expect(listing).rejects.toBeInstanceOf(OtherServer)
  expect([connection.media.getState(), server.tokensSeen()]).toEqual([null, []])
})

test("a cancelled pairing with no address proved forgets the device without sending anything", async () => {
  homeServer()
  const cancel = new AbortController()
  cancel.abort()
  const connection = connect(cancel.signal)

  await connection.signOut()

  expect(mockFetch).not.toHaveBeenCalled()
})

test("a change of network forgets the proof at once, and the token waits until the address proves itself again", async () => {
  const server = homeServer()
  const connection = connect()
  const proving = connection.request(DEVICES_PATH)
  await settle()
  server.answer()
  await proving
  void connection.wake()
  await settle()
  server.answer()
  await until(() => connection.media.getState() !== null)
  const tokensBefore = server.tokensSeen().length
  const challengesBefore = server.challenges()
  expect(connection.media.getState()?.origin).toBe(HOME_LAN)

  for (const listener of mockNetwork) listener({ type: CELLULAR, isConnected: true })
  const mediaAfter = connection.media.getState()
  const listing = connection.request(DEVICES_PATH)
  await until(() => server.challenges() > challengesBefore)

  expect([mediaAfter, server.challenges(), server.tokensSeen().length]).toEqual([null, challengesBefore + 1, tokensBefore])
  server.answer()
  await listing
  expect(server.tokensSeen().slice(tokensBefore)).toContain(DEVICES_PATH)
  connection.suspend()
  expect(mockNetwork.size).toBe(0)
})

test("a network event that changes nothing visible still forgets the proof at once, before the address is read", async () => {
  const server = homeServer()
  const connection = connect()
  const proving = connection.request(DEVICES_PATH)
  await settle()
  server.answer()
  await proving
  void connection.wake()
  await settle()
  server.answer()
  await until(() => connection.media.getState() !== null)
  const tokensBefore = server.tokensSeen().length
  const challengesBefore = server.challenges()

  for (const listener of mockNetwork) listener({ type: WIFI, isConnected: true })
  const mediaAfter = connection.media.getState()
  const listing = connection.request(DEVICES_PATH)
  await until(() => server.challenges() > challengesBefore)

  expect([mediaAfter, server.challenges(), server.tokensSeen().length]).toEqual([null, challengesBefore + 1, tokensBefore])
  server.answer()
  await listing
  expect(server.tokensSeen().slice(tokensBefore)).toContain(DEVICES_PATH)
  connection.suspend()
})

test("a pick notes how the address of each kind answered", async () => {
  const server = homeServer()
  const connection = connect()

  const listing = connection.request(DEVICES_PATH)
  await settle()
  expect(connection.probes.getState()).toEqual({})

  server.answer()
  await listing

  expect(connection.probes.getState()).toEqual({ direct: "answered" })
})

test("once Wi-Fi goes off and no address answers, the store and a chat's failure say the server is unreachable, not another server", async () => {
  const server = homeServer()
  const connection = connect()
  const proving = connection.request(DEVICES_PATH)
  await settle()
  server.answer()
  await proving
  void connection.wake()
  await settle()
  server.answer()
  await until(() => connection.media.getState() !== null)

  mockFetch.mockImplementation(() => Promise.reject(new TypeError("Network request failed")))
  try {
    for (const listener of mockNetwork) listener({ type: CELLULAR, isConnected: true })
    await until(() => connection.store.getState().connection === "unreachable")
    await connection.store.getState().refresh()

    expect(connection.store.getState().connectionFailure).toBe("unreachable")
    await expect(connection.request(DEVICES_PATH)).rejects.toThrow(CONNECTION_NOTES.unreachable)
  } finally {
    connection.suspend()
  }
})

test("a proved address that stops answering before the phone notices fails as unreachable, without the client's error naming the address", async () => {
  const server = homeServer()
  const connection = connect()
  const proving = connection.request(DEVICES_PATH)
  await settle()
  server.answer()
  await proving

  mockFetch.mockImplementation(() => Promise.reject(new Error(REFUSED_AT_ADDRESS)))
  const failure = await connection.request(DEVICES_PATH).catch((error: unknown) => error)

  expect(failure).toBeInstanceOf(NoAnswer)
  expect((failure as Error).message).toBe(CONNECTION_NOTES.unreachable)
})
