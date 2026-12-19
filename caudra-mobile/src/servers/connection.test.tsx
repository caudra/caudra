import { afterEach, beforeEach, describe, expect, jest, test } from "@jest/globals"

import { TICKET_PATH, TICKET_PROTOCOL_PREFIX } from "@/acp/wire"
import { RETRY_FIRST_MS } from "@/chat/machine/model"
import { CONNECTION_NOTES, NoAnswer, OtherServer } from "@/connection/diagnosis"
import { SELF_NODE } from "@/lib/node"
import { SILENT } from "@/lib/notifier"
import { DEVICE_TOKEN, INFO_PATH, type ServerInfo, type TokenStorage } from "@/store/shell"
import { offerNativeSockets } from "@/transport/socket"
import { CONNECT_PROBE_MS } from "~/servers/address"
import { createConnection, type ConnectionDeps, type RecordChange, type ServerConnection } from "~/servers/connection"
import type { ServerRecord } from "~/servers/registry"
import { CHALLENGE_PATH, expectedProof, PAIRING, type Pairing, type Sha256 } from "~/servers/trust"
import { UPGRADE_FIRST_MS, UPGRADE_MAX_MS, UPGRADE_RETRY_MS } from "~/servers/upgrade"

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
const RELAY = "https://quiet-otter.d.caudra.net"
const HOME_TLS = "https://caudra.home.example"
/** A server the phone reaches only over HTTPS, whose proofs outlast a network event that changes nothing visible. */
const OVER_TLS: ServerRecord = { id: "server", name: "home", addresses: [{ kind: "direct", url: HOME_TLS }], lastWorking: HOME_TLS }
/** A server the phone last reached through the relay, which it also lists on the home network. */
const RELAYED: ServerRecord = { id: "server", name: "home", addresses: [{ kind: "direct", url: HOME_LAN }, { kind: "connect", url: RELAY }], lastWorking: RELAY }
const UNREACHABLE = "Network request failed"
/** How the native client fails to reach an address: its message names the address, which the app never shows. */
/** The timer the platform runs, kept before a test fakes them. */
const realSetTimeout = globalThis.setTimeout
const REFUSED_AT_ADDRESS = "fetch failed: java.net.ConnectException: Failed to connect to /192.168.1.20:22837"
const INFO: ServerInfo = { version: "0", pid: 1, started_at: "", ephemeral: false }
const MACHINE = "workstation"
const HUB_NAME = "Studio"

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

/** The proof the paired server answers the challenge `init` carries with. */
function proofFor(init: RequestInit): Promise<string> {
  const { nonce } = JSON.parse(String(init.body)) as { nonce: string }
  const bytes = Uint8Array.from(atob(nonce.replaceAll("-", "+").replaceAll("_", "/") + "="), (char) => char.charCodeAt(0))
  return expectedProof(sha256, VECTOR, new Headers(init.headers).get("Origin")!, bytes)
}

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
    const proof = await proofFor(init)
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

/**
 * The paired server at `HOME_LAN`, which proves `VECTOR` and says it is online at once, but never answers a request
 * for a chat ticket, nor anything else: such a request fails only once aborted, as the native client's does.
 */
function ticketlessServer() {
  let tickets = 0
  mockFetch.mockImplementation(async (url, init) => {
    const { pathname } = new URL(url)
    if (pathname === CHALLENGE_PATH) return Response.json({ proof: await proofFor(init) })
    if (pathname === INFO_PATH) return Response.json(INFO)
    if (pathname === TICKET_PATH) tickets += 1
    return new Promise<Response>((_, reject) => init.signal?.addEventListener("abort", () => reject(init.signal!.reason)))
  })
  return { tickets: () => tickets }
}

function memoryStorage(entries: Record<string, string>): TokenStorage {
  const items = new Map(Object.entries(entries))
  return { getItem: (key) => items.get(key) ?? null, setItem: (key, value) => void items.set(key, value), removeItem: (key) => void items.delete(key) }
}

/**
 * The paired server, reached at `RELAY` and, once the phone comes home, at `HOME_LAN`: both prove `VECTOR` at once and
 * list no devices, and nothing else answers.
 */
function relayedServer() {
  const sent: Sent[] = []
  let home = false
  mockFetch.mockImplementation(async (url, init) => {
    sent.push({ url, init })
    const { origin, pathname } = new URL(url)
    if (origin === HOME_LAN && !home) throw new TypeError(UNREACHABLE)
    if (pathname === DEVICES_PATH) return Response.json([], { status: OK })
    if (pathname !== CHALLENGE_PATH) return new Promise<Response>(() => undefined)
    return Response.json({ proof: await proofFor(init) })
  })
  return {
    comeHome: () => {
      home = true
    },
    challengesAt: (at: string) => sent.filter(({ url }) => url === new URL(CHALLENGE_PATH, at).href).length,
    tokensSentTo: () => sent.filter(({ init }) => new Headers(init.headers).has("Authorization")).map(({ url }) => new URL(url).origin),
  }
}

function connect(pairingSignal?: AbortSignal, server = SERVER, changed: ConnectionDeps["changed"] = () => undefined) {
  const storage = memoryStorage({ [DEVICE_TOKEN]: TOKEN, [PAIRING]: JSON.stringify(VECTOR) })
  const quiet = { read: () => null, write: () => undefined }
  const deps: ConnectionDeps = {
    storage,
    notify: SILENT,
    changed,
    files: { outbox: quiet, snapshot: quiet, wipe: () => undefined },
    followTurn: async () => undefined,
    ...(pairingSignal && { pairingSignal }),
  }
  return createConnection(server, deps)
}

/** Lets every settled promise run its callbacks. */
async function settle() {
  for (let turn = 0; turn < 20; turn += 1) await Promise.resolve()
}

/** Lets timers and the platform's digests run until `ready` holds, a bounded number of turns. */
async function until(ready: () => boolean) {
  for (let turn = 0; turn < 50 && !ready(); turn += 1) await new Promise((resolve) => setTimeout(resolve, 0))
}

/** Runs due fake timers, and lets the platform's digests finish in real time, until `ready` holds, a bounded number of turns. */
async function untilFaked(ready: () => boolean) {
  for (let turn = 0; turn < 200 && !ready(); turn += 1) {
    await new Promise((resolve) => realSetTimeout(resolve, 1))
    await jest.advanceTimersByTimeAsync(0)
  }
}

/** A connection to `RELAYED`, woken, which `use` gets once it settled on the relay, and which sleeps again after. */
async function onRelay(use: (relayed: { server: ReturnType<typeof relayedServer>; changes: RecordChange[]; connection: ServerConnection }) => Promise<void>) {
  const server = relayedServer()
  const changes: RecordChange[] = []
  const connection = connect(undefined, RELAYED, (change) => void changes.push(change))
  try {
    void connection.wake()
    await untilFaked(() => connection.route.getState() !== null)
    expect(connection.route.getState()).toEqual({ url: RELAY, kind: "connect", reach: "checking" })
    await use({ server, changes, connection })
  } finally {
    connection.suspend()
  }
}

/** Waits `ms`, then lets the look it starts end. */
async function after(ms: number, settled: () => boolean) {
  await jest.advanceTimersByTimeAsync(ms)
  await untilFaked(settled)
}

beforeEach(() => {
  mockFetch.mockReset()
})

describe("on the relay", () => {
  beforeEach(() => {
    jest.useFakeTimers({ doNotFake: ["setImmediate", "nextTick", "queueMicrotask"] })
  })
  afterEach(() => {
    jest.useRealTimers()
  })

  test("the app keeps looking for the home address and moves requests there once it proves the paired server", () =>
    onRelay(async ({ server, changes, connection }) => {
      await after(UPGRADE_FIRST_MS, () => connection.route.getState()?.reach === "relay-only")
      expect(connection.route.getState()?.reach).toBe("relay-only")

      server.comeHome()
      await after(UPGRADE_RETRY_MS, () => connection.route.getState()?.url === HOME_LAN)

      expect(connection.route.getState()).toEqual({ url: HOME_LAN, kind: "direct", reach: "closest" })
      expect(changes).toContainEqual({ lastWorking: HOME_LAN })
      await connection.request(DEVICES_PATH)
      expect(server.tokensSentTo().at(-1)).toBe(HOME_LAN)
    }))

  test("in the background the app stops looking", () =>
    onRelay(async ({ server, connection }) => {
      connection.suspend()
      const looked = server.challengesAt(HOME_LAN)

      server.comeHome()
      await after(UPGRADE_MAX_MS, () => false)

      expect(server.challengesAt(HOME_LAN)).toBe(looked)
    }))

  test.each<[string, (connection: ServerConnection) => void]>([
    ["a network change", () => {
      for (const listener of mockNetwork) listener({ type: CELLULAR, isConnected: true })
    }],
    ["a return to the foreground", (connection) => {
      connection.suspend()
      void connection.wake()
    }],
  ])("after %s the app looks again soon, not after the longer wait", (_case, restart) =>
    onRelay(async ({ server, connection }) => {
      await after(UPGRADE_FIRST_MS, () => connection.route.getState()?.reach === "relay-only")
      restart(connection)
      await untilFaked(() => connection.route.getState()?.reach === "checking")
      const looked = server.challengesAt(HOME_LAN)

      server.comeHome()
      await after(UPGRADE_FIRST_MS, () => connection.route.getState()?.url === HOME_LAN)

      expect(server.challengesAt(HOME_LAN)).toBeGreaterThan(looked)
      expect(connection.route.getState()?.url).toBe(HOME_LAN)
    }))

  test("a reconnect moves to the home address at once, though the relay worked last and still answers", () =>
    onRelay(async ({ server, connection }) => {
      server.comeHome()
      void connection.reconnect()
      await untilFaked(() => connection.route.getState()?.url === HOME_LAN)

      expect(connection.route.getState()).toEqual({ url: HOME_LAN, kind: "direct", reach: "closest" })
    }))
})

describe("a chat ticket", () => {
  beforeEach(() => {
    jest.useFakeTimers({ doNotFake: ["setImmediate", "nextTick", "queueMicrotask"] })
  })
  afterEach(() => {
    jest.useRealTimers()
  })

  test("that never comes fails after a probe's time, and the chat asks for another", async () => {
    const server = ticketlessServer()
    const connection = connect()
    try {
      void connection.wake()
      await untilFaked(() => server.tickets() > 0)
      expect(server.tickets()).toBe(1)

      await jest.advanceTimersByTimeAsync(CONNECT_PROBE_MS)
      await after(RETRY_FIRST_MS, () => server.tickets() > 1)

      expect(server.tickets()).toBe(2)
    } finally {
      connection.suspend()
    }
  })
})

/** A chat socket that answers `initialize` and nothing else, and whose close never comes back, as over a connection that died while the phone slept. */
class DeadOnCloseSocket {
  static readonly OPEN = 1
  static opened: DeadOnCloseSocket[] = []
  readyState = DeadOnCloseSocket.OPEN
  private readonly listeners = new Map<string, ((event: unknown) => void)[]>()
  constructor() {
    DeadOnCloseSocket.opened.push(this)
    queueMicrotask(() => this.dispatch("open", {}))
  }
  addEventListener(type: string, listener: (event: unknown) => void) {
    this.listeners.set(type, [...(this.listeners.get(type) ?? []), listener])
  }
  removeEventListener() {}
  send(data: string) {
    const message = JSON.parse(data) as { id?: number; method?: string }
    if (message.method !== "initialize") return
    queueMicrotask(() => this.dispatch("message", { data: JSON.stringify({ jsonrpc: "2.0", id: message.id, result: { protocolVersion: 1, agentCapabilities: {} } }) }))
  }
  close() {}
  private dispatch(type: string, event: unknown) {
    for (const listener of this.listeners.get(type) ?? []) listener(event)
  }
}

/** The paired server at `HOME_LAN`, which proves `VECTOR`, says it is online, and hands out a chat ticket to each request for one. */
function ticketingServer() {
  let tickets = 0
  mockFetch.mockImplementation(async (url, init) => {
    const { pathname } = new URL(url)
    if (pathname === CHALLENGE_PATH) return Response.json({ proof: await proofFor(init) })
    if (pathname === INFO_PATH) return Response.json(INFO)
    if (pathname === TICKET_PATH) return Response.json({ ticket: `ticket-${++tickets}` })
    return new Promise<Response>((_, reject) => init.signal?.addEventListener("abort", () => reject(init.signal!.reason)))
  })
}

describe("the chat socket", () => {
  const platformSocket = globalThis.WebSocket
  beforeEach(() => {
    jest.useFakeTimers({ doNotFake: ["setImmediate", "nextTick", "queueMicrotask"] })
    DeadOnCloseSocket.opened = []
    globalThis.WebSocket = DeadOnCloseSocket as unknown as typeof WebSocket
  })
  afterEach(() => {
    globalThis.WebSocket = platformSocket
    jest.useRealTimers()
  })

  test.each<[string, (connection: ServerConnection) => void]>([
    ["a return to the foreground", (connection) => {
      connection.suspend()
      void connection.wake()
    }],
    ["a reconnect", (connection) => void connection.reconnect()],
  ])("opens again after %s, though the one it closed never said it closed", async (_case, restart) => {
    ticketingServer()
    const connection = connect()
    try {
      void connection.wake()
      await untilFaked(() => connection.store.getState().chatConnection === "open")
      expect(DeadOnCloseSocket.opened).toHaveLength(1)

      restart(connection)
      await after(RETRY_FIRST_MS, () => DeadOnCloseSocket.opened.length > 1)

      expect(DeadOnCloseSocket.opened).toHaveLength(2)
    } finally {
      connection.suspend()
    }
  })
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

test("an Incognito socket opens at its ticket's proved address, stops on suspend and is forgotten on sign-out", async () => {
  const ticket = "private-turn"
  const close = jest.fn<() => void>()
  const opened: string[] = []
  offerNativeSockets((url, protocols) => {
    opened.push(url.href, ...protocols)
    return { readyState: 0, binaryType: "arraybuffer", close, send: () => {}, addEventListener: () => {}, removeEventListener: () => {} }
  })
  mockFetch.mockImplementation(async (url, init) => {
    if (url === HOME_LAN + CHALLENGE_PATH) return Response.json({ proof: await proofFor(init) })
    if (url === HOME_LAN + DEVICES_PATH) return Response.json([])
    if (url === HOME_LAN + "/api/n/self/incognito/ticket" && init.method === "POST") return Response.json({ ticket })
    return new Promise(() => {})
  })
  try {
    const connection = connect()
    const chats = connection.store.getState().incognito
    const id = chats.start({ node: SELF_NODE, cwd: "/work", text: "private" })
    await until(() => opened.length > 0)
    expect(opened).toEqual([HOME_LAN.replace("http:", "ws:") + "/api/n/self/incognito/connect", "caudra.incognito", TICKET_PROTOCOL_PREFIX + ticket])
    connection.suspend()
    expect(close).toHaveBeenCalledTimes(1)
    expect(chats.getState()[id].running).toBe(false)
    expect(chats.getState()[id].turns[0].error).toBeTruthy()
    await connection.signOut()
    expect(chats.getState()).toEqual({})
  } finally {
    offerNativeSockets(null)
  }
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

test("a pick through a network event that changes nothing visible ends at the HTTPS address it proved, without probing again", async () => {
  const server = homeServer()
  const connection = connect(undefined, OVER_TLS)
  try {
    void connection.wake()
    await settle()
    expect(server.challenges()).toBe(1)

    for (const listener of mockNetwork) listener({ type: WIFI, isConnected: true })
    server.answer()
    await until(() => connection.route.getState() !== null)

    expect(connection.route.getState()?.url).toBe(HOME_TLS)
    expect(server.challenges()).toBe(1)
  } finally {
    connection.suspend()
  }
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

test("a wake that reaches the server at another address while it stays online makes that address the one that worked last", async () => {
  let relayAnswers = true
  mockFetch.mockImplementation(async (url, init) => {
    const { origin, pathname } = new URL(url)
    if (origin === RELAY && !relayAnswers) throw new TypeError(UNREACHABLE)
    if (pathname === CHALLENGE_PATH) return Response.json({ proof: await proofFor(init) })
    if (pathname === INFO_PATH) return Response.json(INFO)
    return new Promise<Response>(() => undefined)
  })
  jest.useFakeTimers({ doNotFake: ["setImmediate", "nextTick", "queueMicrotask"] })
  const changes: RecordChange[] = []
  const connection = connect(undefined, RELAYED, (change) => void changes.push(change))
  try {
    void connection.wake()
    await untilFaked(() => connection.store.getState().connection === "online")
    expect(connection.route.getState()?.url).toBe(RELAY)
    const states: string[] = []
    connection.store.subscribe(({ connection: state }) => void states.push(state))

    connection.suspend()
    relayAnswers = false
    void connection.wake()
    await untilFaked(() => changes.some((change) => change.lastWorking === HOME_LAN))

    expect(connection.route.getState()?.url).toBe(HOME_LAN)
    expect(changes).toContainEqual({ lastWorking: HOME_LAN })
    expect(new Set(states)).toEqual(new Set(["online"]))
  } finally {
    connection.suspend()
    jest.useRealTimers()
  }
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

test("the machine's name the server reports reaches the record once", () => {
  const changes: RecordChange[] = []
  const connection = connect(undefined, SERVER, (change) => void changes.push(change))
  try {
    connection.store.setState({ info: { ...INFO, host: MACHINE } })
    connection.store.setState({ info: { ...INFO, host: MACHINE } })

    expect(changes).toEqual([{ hostName: MACHINE }])
  } finally {
    connection.suspend()
  }
})

test("the name the hub goes by wins over its host name, and a rename reaches the record", () => {
  const changes: RecordChange[] = []
  const connection = connect(undefined, SERVER, (change) => void changes.push(change))
  try {
    connection.store.setState({ info: { ...INFO, host: MACHINE, name: HUB_NAME } })
    connection.store.setState({ info: { ...INFO, host: MACHINE, name: MACHINE } })

    expect(changes).toEqual([{ hostName: HUB_NAME }, { hostName: MACHINE }])
  } finally {
    connection.suspend()
  }
})
