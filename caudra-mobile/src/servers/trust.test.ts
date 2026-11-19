import { expect, test } from "bun:test"

import { CONNECTION_NOTES, NoAnswer, OtherServer, PAIRING_UNAVAILABLE, transportFailure, UNVOUCHED_ORIGIN } from "@/connection/diagnosis"
import { DEVICE_TOKEN, INFO_PATH, LOGIN_PATH, UNAUTHORIZED, type TokenStorage } from "@/store/shell"
import { firstReachable, probeOrder, type Address } from "~/servers/address"
import {
  CHALLENGE_PATH,
  createTrust,
  expectedProof,
  guarded,
  NO_REDIRECTS,
  PAIRING,
  SIGNED_IN_AT,
  storedPairing,
  UNREADABLE_SIGN_IN,
  type AddressedFetch,
  type Pairing,
  type RawFetch,
  type Sha256,
} from "~/servers/trust"

/** The vector `caudra-serve/src/device_proof.rs` checks its proof against. */
const VECTOR: Pairing = { server: "gYja-j5OURPp6xatEzXR4Q", device: "AAAAAAAAAAAAAAAAAAAAAA", key: "LaWmasF9pRmqPesYucuPqsdaDdHujKyWS43CiPTscb8" }
const VECTOR_ORIGIN = "http://192.168.1.20:22837"
const VECTOR_NONCE = new Uint8Array(32).fill(9)
const VECTOR_PROOF = "VSnaIG1MzXN8nTFFzEk0vDE7jWrb5tXdF7Mpfd3f8Zk"
const OTHER_PAIRING: Pairing = { server: "c3RyYW5nZXJzZXJ2ZXJpZA", device: VECTOR.device, key: "c3RyYW5nZXJrZXlzdHJhbmdlcmtleXN0cmFuZ2Vya2U" }
const HOME_LAN = "http://192.168.1.20:22837"
const CONNECT = "https://quiet-otter.d.caudra.net"
const ELSEWHERE = "http://10.0.0.5:22837"
const TOKEN = "device-token"
const ADDRESSES: Address[] = [
  { kind: "direct", url: HOME_LAN },
  { kind: "connect", url: CONNECT },
]
const NOT_FOUND = 404
const FORBIDDEN = 403
const SERVICE_UNAVAILABLE = 503
const FOUND = 302
const PROVED = "proved"
const OTHER_SERVER = "other-server"
const UNVOUCHED = "unvouched-origin"
const UNREADABLE = "pairing-unreadable"
const UNPAIRED_ADDRESS = "unpaired-address"
const KEYLESS = "pairing-unavailable"
const LOGIN_CODE = "login-code"
const TIMEOUT = "timeout"
/** How the native client fails a request its caller aborted: a plain error, so only the signal tells it apart. */
const ABORTED = "fetch failed: The operation was aborted."
const PROBE_MS = 1000
const LONG_PROBE_MS = 60_000
const NO_PAIRING = { kind: "none" }
const KEPT = { kind: "paired", pairing: VECTOR }

const sha256: Sha256 = async (data) => new Uint8Array(await crypto.subtle.digest("SHA-256", data))

type Handler = (path: string, init: RequestInit) => Promise<Response>

function memoryStorage(entries: Record<string, string> = {}): TokenStorage {
  const items = new Map(Object.entries(entries))
  return { getItem: (key) => items.get(key) ?? null, setItem: (key, value) => void items.set(key, value), removeItem: (key) => void items.delete(key) }
}

function originOf(init: RequestInit): string {
  return new Headers(init.headers).get("Origin")!
}

/** A Caudra server that proves `pairing`, answering a challenge for whichever origin the request names. */
function caudra(pairing: Pairing, status = 200): Handler {
  return async (path, init) => {
    if (path !== CHALLENGE_PATH) return new Response(null, { status })
    const { nonce } = JSON.parse(String(init.body)) as { nonce: string }
    const bytes = Uint8Array.from(atob(nonce.replaceAll("-", "+").replaceAll("_", "/") + "="), (char) => char.charCodeAt(0))
    return Response.json({ proof: await expectedProof(sha256, pairing, originOf(init), bytes) })
  }
}

/** A Caudra server too old to know the challenge. */
function oldCaudra(status = 200): Handler {
  return async (path) => new Response(null, { status: path === CHALLENGE_PATH ? NOT_FOUND : status })
}

/** A Caudra server reached at an address its connection does not vouch for, as through a forwarder. */
function unvouched(): Handler {
  return async () => Response.json({ reason: UNVOUCHED_ORIGIN, message: "" }, { status: FORBIDDEN })
}

/** The paired server, which could not open its pairing key as it started. */
function keyless(): Handler {
  return async () => Response.json({ reason: PAIRING_UNAVAILABLE, message: "" }, { status: SERVICE_UNAVAILABLE })
}

/** A host that redirects every request elsewhere, as a captive portal does. */
function redirecting(): Handler {
  return async () => new Response(null, { status: FOUND, headers: { Location: CONNECT } })
}

/** The network the phone is on: what answers at each origin, every token each one saw, and how each was asked. */
function network(hosts: Record<string, Handler>) {
  const tokensSeen: Record<string, string[]> = {}
  const redirects: (RequestRedirect | undefined)[] = []
  const at = (origin: string, path: string, init: RequestInit = {}) => {
    const authorization = new Headers(init.headers).get("Authorization")
    if (authorization) (tokensSeen[origin] ??= []).push(authorization)
    redirects.push(init.redirect)
    const host = hosts[origin]
    return host ? host(path, init) : Promise.reject(new TypeError("Network request failed"))
  }
  const raw: RawFetch = (url, init) => at(new URL(url).origin, new URL(url).pathname, init)
  return { raw, at, tokensSeen, redirects }
}

function paired(pairing: Pairing | null) {
  return memoryStorage({ [DEVICE_TOKEN]: TOKEN, ...(pairing && { [PAIRING]: JSON.stringify(pairing) }) })
}

/** A device that signed in at `at` and keeps no pairing, as one of a server too old to give one. */
function unpaired(at: string) {
  return memoryStorage({ [DEVICE_TOKEN]: TOKEN, [SIGNED_IN_AT]: at })
}

function trustOn(storage: TokenStorage, raw: RawFetch, signal?: AbortSignal, connectOrigin?: () => string | null) {
  return createTrust({ storage, fetch: raw, sha256, random: (bytes) => crypto.getRandomValues(new Uint8Array(bytes)), ...(signal && { signal }), ...(connectOrigin && { connectOrigin }) })
}

/** A host that answers only once `answer` is called, or fails once the request's signal aborts. */
function held(handler: Handler) {
  let release = () => {}
  const answered = new Promise<void>((resolve) => (release = resolve))
  const host: Handler = (path, init) =>
    new Promise((resolve, reject) => {
      init.signal?.addEventListener("abort", () => reject(init.signal?.reason))
      void answered.then(() => resolve(handler(path, init)))
    })
  return { host, answer: () => release() }
}

/** A connection's requests at `start`, signed with the device token, that pick an address as the app does. */
function connection(storage: TokenStorage, hosts: Record<string, Handler>, start: string) {
  const net = network(hosts)
  const trust = trustOn(storage, net.raw)
  let origin = start
  const pick = async () => {
    trust.reset()
    const { url, failure } = await firstReachable(probeOrder(ADDRESSES, null), trust.probe)
    if (url !== null) origin = url
    return failure
  }
  const send: AddressedFetch = (at, path, init = {}) => {
    const headers = new Headers(init.headers)
    const token = storage.getItem(DEVICE_TOKEN)
    if (token && path !== LOGIN_PATH) headers.set("Authorization", `Bearer ${token}`)
    headers.set("Origin", at)
    return net.at(at, path, { ...init, headers, redirect: NO_REDIRECTS })
  }
  return { fetch: guarded(trust, () => origin, pick, send), trust, net, origin: () => origin, pick }
}

/** A server at `HOME_LAN` that signs a device in with `reply`, proves `pairing`, and answers anything else with `status`. */
function signingIn(reply: object, pairing: Pairing, status: number): Handler {
  const proving = caudra(pairing, status)
  return async (path, init) => (path === LOGIN_PATH ? Response.json(reply) : proving(path, init))
}

test("the proof matches the vector the server checks", async () => {
  expect(await expectedProof(sha256, VECTOR, VECTOR_ORIGIN, VECTOR_NONCE)).toBe(VECTOR_PROOF)
})

test.each<[string, Record<string, Handler>, string | null, string]>([
  ["another Caudra server at the home address is skipped for the paired one", { [HOME_LAN]: caudra(OTHER_PAIRING), [CONNECT]: caudra(VECTOR) }, CONNECT, OTHER_SERVER],
  ["an old server at the home address is skipped for the paired one", { [HOME_LAN]: oldCaudra(), [CONNECT]: caudra(VECTOR) }, CONNECT, OTHER_SERVER],
  ["a host relaying to the paired server is skipped", { [HOME_LAN]: (path, init) => caudra(VECTOR)(path, { ...init, headers: { Origin: CONNECT } }), [CONNECT]: caudra(VECTOR) }, CONNECT, OTHER_SERVER],
  ["the paired server refusing to vouch for a forwarded address is skipped", { [HOME_LAN]: unvouched(), [CONNECT]: caudra(VECTOR) }, CONNECT, OTHER_SERVER],
  ["a host that redirects is skipped", { [HOME_LAN]: redirecting(), [CONNECT]: caudra(VECTOR) }, CONNECT, OTHER_SERVER],
  ["the paired server at home is picked first", { [HOME_LAN]: caudra(VECTOR), [CONNECT]: caudra(VECTOR) }, HOME_LAN, PROVED],
])("roaming: %s", async (_case, hosts, picked, home) => {
  const net = network(hosts)
  const trust = trustOn(paired(VECTOR), net.raw)

  const reached = await firstReachable(probeOrder(ADDRESSES, HOME_LAN), trust.probe)

  expect(reached.url).toBe(picked)
  expect(trust.admits(HOME_LAN) ? PROVED : OTHER_SERVER).toBe(home)
  expect(net.redirects.every((redirect) => redirect === NO_REDIRECTS)).toBe(true)
})

test("no address that proves the paired server leaves the app on other-server", async () => {
  const net = network({ [HOME_LAN]: caudra(OTHER_PAIRING) })
  const trust = trustOn(paired(VECTOR), net.raw)

  expect(await firstReachable(probeOrder(ADDRESSES, null), trust.probe)).toEqual({ url: null, failure: OTHER_SERVER })
})

test.each<[string, Record<string, Handler>, string]>([
  ["a forwarded address the paired server does not vouch for names allowed_origins", { [HOME_LAN]: unvouched() }, UNVOUCHED],
  ["a pairing record the app cannot read fails before any request", { [HOME_LAN]: caudra(VECTOR) }, UNREADABLE],
  ["the paired server without its pairing key says so, rather than passing for another server", { [HOME_LAN]: keyless() }, KEYLESS],
])("%s", async (_case, hosts, failure) => {
  const net = network(hosts)
  const storage = failure === UNREADABLE ? memoryStorage({ [DEVICE_TOKEN]: TOKEN, [PAIRING]: "{" }) : paired(VECTOR)
  const trust = trustOn(storage, net.raw)

  expect(await firstReachable([{ url: HOME_LAN, timeoutMs: PROBE_MS }], trust.probe)).toEqual({ url: null, failure })
  expect(trust.admits(HOME_LAN)).toBe(false)
})

test("a proof that arrives after the app reset its proofs proves nothing", async () => {
  const { host, answer } = held(caudra(VECTOR))
  const trust = trustOn(paired(VECTOR), network({ [HOME_LAN]: host }).raw)

  const probing = trust.probe({ url: HOME_LAN, timeoutMs: PROBE_MS })
  trust.reset()
  answer()

  expect(await probing).toBeNull()
  expect(trust.admits(HOME_LAN)).toBe(false)
})

test("cancelling the pairing stops a challenge in flight", async () => {
  const cancel = new AbortController()
  const { host } = held(caudra(VECTOR))
  const trust = trustOn(paired(VECTOR), network({ [HOME_LAN]: host }).raw, cancel.signal)

  const probing = trust.probe({ url: HOME_LAN, timeoutMs: LONG_PROBE_MS })
  cancel.abort()

  expect(await probing).toBe(TIMEOUT)
  expect(trust.proved(HOME_LAN)).toBe(false)
})

test("the token never reaches an address that did not prove the paired server", async () => {
  const app = connection(paired(VECTOR), { [HOME_LAN]: caudra(OTHER_PAIRING), [CONNECT]: caudra(VECTOR) }, HOME_LAN)

  const response = await app.fetch(INFO_PATH)

  expect(response.ok).toBe(true)
  expect(app.origin()).toBe(CONNECT)
  expect(app.net.tokensSeen[HOME_LAN]).toBeUndefined()
})

test("once paired, an old server's 404 to the challenge is a failed proof, never the old way in", async () => {
  const app = connection(paired(VECTOR), { [HOME_LAN]: oldCaudra() }, HOME_LAN)

  await expect(app.fetch(INFO_PATH)).rejects.toBeInstanceOf(OtherServer)
  expect(app.net.tokensSeen).toEqual({})
})

test("a redirect from the address that proved the paired server fails the request", async () => {
  const proving = caudra(VECTOR)
  const app = connection(paired(VECTOR), { [HOME_LAN]: (path, init) => (path === CHALLENGE_PATH ? proving(path, init) : redirecting()(path, init)) }, HOME_LAN)
  await app.pick()

  await expect(app.fetch(INFO_PATH)).rejects.toBeInstanceOf(OtherServer)
})

test("an address proved before the app went to the background proves itself again before the token goes there", async () => {
  const app = connection(paired(VECTOR), { [HOME_LAN]: caudra(OTHER_PAIRING), [CONNECT]: caudra(VECTOR) }, CONNECT)
  await app.pick()
  expect(app.trust.vouches(CONNECT)).toBe(true)

  app.trust.reset()

  expect([app.trust.admits(CONNECT), app.trust.vouches(CONNECT)]).toEqual([false, false])
  expect((await app.fetch(INFO_PATH)).ok).toBe(true)
  expect(app.trust.vouches(CONNECT)).toBe(true)
})

test("with no pairing kept at all, a 401 from where the device signed in reaches the store, so an app of an old server learns it was signed out", async () => {
  const app = connection(unpaired(HOME_LAN), { [HOME_LAN]: oldCaudra(UNAUTHORIZED) }, HOME_LAN)

  expect((await app.fetch(INFO_PATH)).status).toBe(UNAUTHORIZED)
  expect(app.trust.vouches(HOME_LAN)).toBe(true)
})

test("a 401 from the address that proved the paired server reaches the store", async () => {
  const app = connection(paired(VECTOR), { [CONNECT]: caudra(VECTOR, UNAUTHORIZED) }, CONNECT)
  await app.pick()

  expect((await app.fetch(INFO_PATH)).status).toBe(UNAUTHORIZED)
})

test("an old server with no pairing is reached where the device signed in, a 401 to the probe included", async () => {
  const app = connection(unpaired(HOME_LAN), { [HOME_LAN]: oldCaudra(UNAUTHORIZED), [CONNECT]: oldCaudra() }, CONNECT)
  await app.pick()

  expect(app.origin()).toBe(HOME_LAN)
  expect(app.trust.admits(HOME_LAN)).toBe(true)
})

test("signing in keeps the pairing the answer carries, and only the address that then proves it may sign the device out", async () => {
  const storage = paired(OTHER_PAIRING)
  const app = connection(storage, { [HOME_LAN]: signingIn({ token: TOKEN, pairing: VECTOR }, VECTOR, UNAUTHORIZED) }, HOME_LAN)

  await app.fetch(LOGIN_PATH, { method: "POST" })

  expect([storedPairing(storage), app.trust.vouches(HOME_LAN), app.trust.signedInAt()]).toEqual([KEPT, false, HOME_LAN])
  expect((await app.fetch(INFO_PATH)).status).toBe(UNAUTHORIZED)
  expect(app.trust.vouches(HOME_LAN)).toBe(true)
})

test("a sign-in a stranger answered, without proving the pairing it gave, never signs the device out", async () => {
  const storage = paired(null)
  const app = connection(storage, { [HOME_LAN]: signingIn({ token: TOKEN, pairing: VECTOR }, OTHER_PAIRING, UNAUTHORIZED) }, HOME_LAN)

  await app.fetch(LOGIN_PATH, { method: "POST" })

  await expect(app.fetch(INFO_PATH)).rejects.toBeInstanceOf(OtherServer)
  expect(app.net.tokensSeen).toEqual({})
})

test("a sign-in asks the server for a pairing, keeping what the store sent", async () => {
  const bodies: unknown[] = []
  const answering = signingIn({ token: TOKEN, pairing: VECTOR }, VECTOR, UNAUTHORIZED)
  const app = connection(paired(null), { [HOME_LAN]: (path, init) => (bodies.push(JSON.parse(String(init.body))), answering(path, init)) }, HOME_LAN)

  await app.fetch(LOGIN_PATH, { method: "POST", body: JSON.stringify({ code: LOGIN_CODE }) })

  expect(bodies).toEqual([{ code: LOGIN_CODE, pairing: true }])
})

test("signing in at an old server drops the pairing of the device before", async () => {
  const storage = paired(OTHER_PAIRING)
  const app = connection(storage, { [HOME_LAN]: signingIn({ token: TOKEN }, VECTOR, UNAUTHORIZED) }, HOME_LAN)

  await app.fetch(LOGIN_PATH, { method: "POST" })

  expect(storedPairing(storage)).toEqual(NO_PAIRING)
  expect(trustOn(storage, network({}).raw).admits(HOME_LAN)).toBe(true)
})

test.each<[string, object]>([
  ["a pairing missing a field", { token: TOKEN, pairing: { server: VECTOR.server } }],
  ["a pairing that is not an object", { token: TOKEN, pairing: VECTOR.key }],
])("a sign-in answer with %s fails, keeping what the app kept before", async (_case, reply) => {
  const storage = paired(OTHER_PAIRING)
  const app = connection(storage, { [HOME_LAN]: signingIn(reply, VECTOR, UNAUTHORIZED) }, HOME_LAN)

  await expect(app.fetch(LOGIN_PATH, { method: "POST" })).rejects.toThrow(UNREADABLE_SIGN_IN)
  expect(storedPairing(storage)).toEqual({ kind: "paired", pairing: OTHER_PAIRING })
})

test("a pairing learned from the server is kept without proving anything, and forgotten on sign-out", () => {
  const storage = paired(null)
  const trust = trustOn(storage, network({}).raw)

  trust.learn(VECTOR)
  expect([storedPairing(storage), trust.admits(HOME_LAN), trust.admits(ELSEWHERE)]).toEqual([KEPT, false, false])

  trust.forget()
  expect(storedPairing(storage)).toEqual(NO_PAIRING)
})

test("with no address answering at all, a request fails as unreachable and sends no token", async () => {
  const app = connection(paired(VECTOR), {}, HOME_LAN)

  const failure = await app.fetch(INFO_PATH).catch((error: unknown) => error)

  expect(failure).toBeInstanceOf(NoAnswer)
  expect([transportFailure(failure), (failure as Error).message]).toEqual(["unreachable", CONNECTION_NOTES.unreachable])
  expect(app.net.tokensSeen).toEqual({})
})

test("a proved address that stops answering fails as unreachable, without naming the address", async () => {
  const hosts: Record<string, Handler> = { [HOME_LAN]: caudra(VECTOR) }
  const app = connection(paired(VECTOR), hosts, HOME_LAN)
  await app.fetch(INFO_PATH)
  delete hosts[HOME_LAN]

  const failure = await app.fetch(INFO_PATH).catch((error: unknown) => error)

  expect(failure).toBeInstanceOf(NoAnswer)
  expect([transportFailure(failure), (failure as Error).message]).toEqual(["unreachable", CONNECTION_NOTES.unreachable])
})

test("a request its caller aborts fails with the client's abort, not as unreachable", async () => {
  const aborted = new Error(ABORTED)
  const hosts: Record<string, Handler> = { [HOME_LAN]: caudra(VECTOR) }
  const app = connection(paired(VECTOR), hosts, HOME_LAN)
  await app.fetch(INFO_PATH)
  hosts[HOME_LAN] = (_path, init) => new Promise((_resolve, reject) => init.signal?.addEventListener("abort", () => reject(aborted)))
  const abort = new AbortController()

  const pending = app.fetch(INFO_PATH, { signal: abort.signal }).catch((error: unknown) => error)
  abort.abort()

  expect(await pending).toBe(aborted)
})

test("with an address answering but not proving itself, a request fails as another server", async () => {
  const app = connection(paired(VECTOR), { [HOME_LAN]: caudra(OTHER_PAIRING) }, HOME_LAN)

  const failure = await app.fetch(INFO_PATH).catch((error: unknown) => error)

  expect(failure).toBeInstanceOf(OtherServer)
  expect(transportFailure(failure)).toBe(OTHER_SERVER)
  expect(app.net.tokensSeen).toEqual({})
})

test("after a network event, the next request proves a plain HTTP address again before the token goes there", async () => {
  let challenges = 0
  const proving = caudra(VECTOR)
  const app = connection(paired(VECTOR), { [HOME_LAN]: (path, init) => ((challenges += path === CHALLENGE_PATH ? 1 : 0), proving(path, init)) }, HOME_LAN)
  await app.fetch(INFO_PATH)

  app.trust.moved()

  expect(app.trust.admits(HOME_LAN)).toBe(false)
  await app.fetch(INFO_PATH)
  expect([challenges, app.net.tokensSeen[HOME_LAN]?.length]).toEqual([2, 2])
})

test("a network event leaves a proof over HTTPS, whose certificate names the address", async () => {
  const app = connection(paired(VECTOR), { [CONNECT]: caudra(VECTOR) }, CONNECT)
  await app.pick()

  app.trust.moved()

  expect(app.trust.admits(CONNECT)).toBe(true)
})

test.each<[string, string, boolean]>([
  ["over plain HTTP proves nothing", HOME_LAN, false],
  ["over HTTPS still proves the address", CONNECT, true],
])("a proof that arrives after a network event %s", async (_case, origin, kept) => {
  const { host, answer } = held(caudra(VECTOR))
  const trust = trustOn(paired(VECTOR), network({ [origin]: host }).raw)

  const probing = trust.probe({ url: origin, timeoutMs: PROBE_MS })
  trust.moved()
  answer()

  expect(await probing).toBeNull()
  expect(trust.admits(origin)).toBe(kept)
})

test("with no pairing, the token goes where the device signed in, never to another address the server listed", async () => {
  const app = connection(unpaired(CONNECT), { [HOME_LAN]: oldCaudra(), [CONNECT]: oldCaudra() }, HOME_LAN)

  expect((await app.fetch(INFO_PATH)).ok).toBe(true)

  expect(app.origin()).toBe(CONNECT)
  expect(app.net.tokensSeen[HOME_LAN]).toBeUndefined()
  expect(app.net.tokensSeen[CONNECT]).toHaveLength(1)
})

test("with no pairing, a 401 from an address other than where the device signed in never signs it out", async () => {
  const app = connection(unpaired(CONNECT), { [HOME_LAN]: oldCaudra(UNAUTHORIZED) }, HOME_LAN)

  const failure = await app.fetch(INFO_PATH).catch((error: unknown) => error)

  expect(failure).toBeInstanceOf(NoAnswer)
  expect(transportFailure(failure)).toBe(UNPAIRED_ADDRESS)
  expect([app.trust.vouches(HOME_LAN), app.net.tokensSeen]).toEqual([false, {}])
})

test("with no pairing, the HTTPS connect address is trusted beside where the device signed in, and no other", () => {
  const trust = trustOn(unpaired(HOME_LAN), network({}).raw, undefined, () => CONNECT)

  expect([HOME_LAN, CONNECT, ELSEWHERE].map(trust.admits)).toEqual([true, true, false])
})
