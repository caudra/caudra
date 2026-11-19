import { z } from "zod"

import { NoAnswer, OtherServer, responseFailure, transportFailure, type ConnectionFailure } from "@/connection/diagnosis"
import { fromBase64, toBase64 } from "@/lib/base64"
import { INFO_PATH, LOGIN_PATH, UNAUTHORIZED, type Fetch, type TokenStorage } from "@/store/shell"
import type { Candidate } from "~/servers/address"

/** Where the app keeps what its server gave it to prove itself later, beside the device token. */
export const PAIRING = "caudra-pairing"
/** Where the app keeps the origin the user's sign-in link pointed at, the one address a device with no pairing trusts. */
export const SIGNED_IN_AT = "caudra-signed-in-at"
export const CHALLENGE_PATH = "/api/devices/challenge"
export const PAIRING_PATH = "/api/devices/self/pairing"
/** Follows no redirect, so a request reaches the address it names or fails. */
export const NO_REDIRECTS = "manual"
export const NO_COOKIES = "omit"
export const UNREADABLE_SIGN_IN = "The server's sign-in answer carried a pairing this app cannot read"
const NONCE_BYTES = 32
const HMAC_BLOCK_BYTES = 64
const INNER_PAD = 0x36
const OUTER_PAD = 0x5c
const FIELD_END = 0
const PROOF_PURPOSE = "caudra pairing proof v1"
const FORBIDDEN = 403
const SERVICE_UNAVAILABLE = 503
const REDIRECTS = { from: 300, to: 399 }
const POST = "POST"
const HTTPS = "https:"
const JSON_TYPE = "application/json"
const PAIRING_FIELD = "pairing"
/** How a pick fails where no address answered at all, rather than one answering without proving itself, or where the only addresses that answered are ones this device without a pairing never sends its token to. */
const PASSED_ON: ReadonlySet<ConnectionFailure> = new Set(["unreachable", "timeout", "tls", "unpaired-address"])

const pairingSchema = z.object({ server: z.string(), device: z.string(), key: z.string() })
const proofSchema = z.object({ proof: z.string() })

export type Pairing = z.output<typeof pairingSchema>
/** What the app kept of its pairing: none from a server too old to give one, the pairing, or a record it cannot read. */
export type StoredPairing = { kind: "none" } | { kind: "paired"; pairing: Pairing } | { kind: "unreadable" }
export type Sha256 = (data: Uint8Array<ArrayBuffer>) => Promise<Uint8Array<ArrayBuffer>>
/** A request to a full URL, as the probes send it, outside the gate and the chosen address. */
export type RawFetch = (url: string, init: RequestInit) => Promise<Response>
/** A request to `path` at the origin `at`, which never leaves that origin. */
export type AddressedFetch = (at: string, path: string, init?: RequestInit) => Promise<Response>

export interface TrustDeps {
  storage: TokenStorage
  fetch: RawFetch
  sha256: Sha256
  random: (bytes: number) => Uint8Array<ArrayBuffer>
  /** The server's HTTPS `caudra connect` origin, whose certificate names it, when it listed one. */
  connectOrigin?: () => string | null
  /** Cancels every probe in flight, and each one after it. */
  signal?: AbortSignal
}

/** Which addresses proved, since the app last picked one or woke, that they are the server this device paired with. */
export interface Trust {
  /** Whether the device token may go to `origin`: one that proved itself, or while the app keeps no pairing at all, where it signed in or the HTTPS connect address. */
  admits: (origin: string) => boolean
  /** Whether a 401 from `origin` means this device is signed out: an origin the token may go to. */
  vouches: (origin: string) => boolean
  /** Whether `origin` proved itself in this generation. */
  proved: (origin: string) => boolean
  /** Counts the resets and network changes, so work begun before one can tell it is stale. */
  generation: () => number
  /** Counts what makes a proof by `origin` stale: every reset, and for an origin without HTTPS, every network change too. */
  epoch: (origin: string) => number
  /** Forgets every address proved, before the app picks one again and when it goes to the background. */
  reset: () => void
  /** Forgets every proof given over plain HTTP, since the phone's network may have changed under it. A proof over HTTPS stays: every request there checks the certificate that names the origin. */
  moved: () => void
  /** Probes `candidate`: by challenge once the server gave a pairing, else by asking for its info as before. */
  probe: (candidate: Candidate) => Promise<ConnectionFailure | null>
  /** A sign-in at `origin` answered `body`: the device it made keeps the pairing the answer carries, and none from before. Throws when the pairing is there but unreadable. */
  signedIn: (origin: string, body: unknown) => void
  /** Where this device last signed in. */
  signedInAt: () => string | null
  /** Keeps the pairing a server gave a device that signed in before servers handed it out with the token. */
  learn: (body: unknown) => void
  forget: () => void
}

/** A signal that aborts once any of `signals` does. */
export function either(...signals: AbortSignal[]): AbortSignal {
  const controller = new AbortController()
  for (const signal of signals) {
    if (signal.aborted) controller.abort(signal.reason)
    else signal.addEventListener("abort", () => controller.abort(signal.reason), { once: true })
  }
  return controller.signal
}

function base64url(bytes: Uint8Array): string {
  return toBase64(bytes).replaceAll("+", "-").replaceAll("/", "_").replace(/=+$/, "")
}

function fromBase64url(text: string): Uint8Array<ArrayBuffer> {
  const padded = text.replaceAll("-", "+").replaceAll("_", "/")
  return fromBase64(padded.padEnd(Math.ceil(padded.length / 4) * 4, "="))
}

function concat(...parts: Uint8Array[]): Uint8Array<ArrayBuffer> {
  const joined = new Uint8Array(parts.reduce((length, part) => length + part.length, 0))
  let at = 0
  for (const part of parts) {
    joined.set(part, at)
    at += part.length
  }
  return joined
}

/** Compares in time that depends on the length alone, so a guess learns nothing from how fast it fails. */
function sameBytes(first: Uint8Array, second: Uint8Array): boolean {
  if (first.length !== second.length) return false
  let difference = 0
  for (const [index, byte] of first.entries()) difference |= byte ^ second[index]!
  return difference === 0
}

export function isRedirect(status: number): boolean {
  return status >= REDIRECTS.from && status <= REDIRECTS.to
}

/** HMAC-SHA-256 (RFC 2104) over `fields`, each followed by a zero byte, as the server makes it. Hermes has no Web Crypto, so it takes the platform's SHA-256. */
export async function hmac(sha256: Sha256, key: Uint8Array, fields: readonly Uint8Array[]): Promise<Uint8Array<ArrayBuffer>> {
  const block = new Uint8Array(HMAC_BLOCK_BYTES)
  block.set(key.length > HMAC_BLOCK_BYTES ? await sha256(new Uint8Array(key)) : key)
  const message = concat(...fields.flatMap((field) => [field, Uint8Array.of(FIELD_END)]))
  const inner = await sha256(concat(block.map((byte) => byte ^ INNER_PAD), message))
  return sha256(concat(block.map((byte) => byte ^ OUTER_PAD), inner))
}

function proofBytes(sha256: Sha256, pairing: Pairing, origin: string, nonce: Uint8Array): Promise<Uint8Array<ArrayBuffer>> {
  const text = new TextEncoder()
  const fields = [text.encode(PROOF_PURPOSE), text.encode(pairing.server), text.encode(origin), nonce]
  return hmac(sha256, fromBase64url(pairing.key), fields)
}

/** What the paired server answers to `nonce` sent from `origin`. */
export async function expectedProof(sha256: Sha256, pairing: Pairing, origin: string, nonce: Uint8Array): Promise<string> {
  return base64url(await proofBytes(sha256, pairing, origin, nonce))
}

export function storedPairing(storage: TokenStorage): StoredPairing {
  const text = storage.getItem(PAIRING)
  if (text === null) return { kind: "none" }
  const pairing = pairingSchema.safeParse(parsed(text))
  return pairing.success ? { kind: "paired", pairing: pairing.data } : { kind: "unreadable" }
}

/** The pairing a sign-in answer carries, or null where a server too old to give one left it out. Throws where the answer holds one this app cannot read. */
function signInPairing(body: unknown): Pairing | null {
  if (typeof body !== "object" || body === null) throw new Error(UNREADABLE_SIGN_IN)
  if (!(PAIRING_FIELD in body)) return null
  const pairing = pairingSchema.safeParse(body[PAIRING_FIELD])
  if (!pairing.success) throw new Error(UNREADABLE_SIGN_IN)
  return pairing.data
}

/** The sign-in `init` sends, asking the server for a pairing with the token, which a browser never does. */
function askingForPairing(init: RequestInit | undefined): RequestInit | undefined {
  const body = typeof init?.body === "string" ? parsed(init.body) : null
  if (typeof body !== "object" || body === null) return init
  return { ...init, body: JSON.stringify({ ...body, [PAIRING_FIELD]: true }) }
}

export function parsed(text: string): unknown {
  try {
    return JSON.parse(text)
  } catch {
    return null
  }
}

/** What `response` said, once read, and a response that can still be read. */
export async function reread(response: Response): Promise<{ text: string; response: Response }> {
  const text = await response.text()
  return { text, response: new Response(text, { status: response.status, statusText: response.statusText, headers: response.headers }) }
}

function overHttps(origin: string): boolean {
  return new URL(origin).protocol === HTTPS
}

export function createTrust({ storage, fetch, sha256, random, connectOrigin = () => null, signal: cancel }: TrustDeps): Trust {
  const proved = new Set<string>()
  let generation = 0
  let resets = 0
  const epoch = (origin: string) => (overHttps(origin) ? resets : generation)

  /** What `url` answers at `path`, sent as a page it served would send it, or why it did not. */
  async function answer(url: string, path: string, timeoutMs: number, body?: string): Promise<ConnectionFailure | Response> {
    const timeout = AbortSignal.timeout(timeoutMs)
    const signal = cancel === undefined ? timeout : either(timeout, cancel)
    const headers: Record<string, string> = { Origin: url }
    if (body !== undefined) headers["Content-Type"] = JSON_TYPE
    try {
      const response = await fetch(new URL(path, url).href, { method: body === undefined ? undefined : POST, headers, body, signal, credentials: NO_COOKIES, redirect: NO_REDIRECTS })
      return isRedirect(response.status) ? "other-server" : response
    } catch (error) {
      return signal.aborted ? "timeout" : transportFailure(error)
    }
  }

  async function proves(pairing: Pairing, origin: string, nonce: Uint8Array, response: Response): Promise<boolean> {
    const body = proofSchema.safeParse(response.ok ? await response.json().catch(() => null) : null)
    if (!body.success) return false
    let given: Uint8Array
    try {
      given = fromBase64url(body.data.proof)
    } catch {
      return false
    }
    return sameBytes(given, await proofBytes(sha256, pairing, origin, nonce))
  }

  /** Proves `url` for the epoch the challenge began in, and only while that one lasts. */
  async function challenge(pairing: Pairing, { url, timeoutMs }: Candidate): Promise<ConnectionFailure | null> {
    const began = epoch(url)
    const nonce = random(NONCE_BYTES)
    const response = await answer(url, CHALLENGE_PATH, timeoutMs, JSON.stringify({ device: pairing.device, nonce: base64url(nonce) }))
    if (typeof response === "string") return response
    if (response.status === FORBIDDEN || response.status === SERVICE_UNAVAILABLE) return responseFailure(response.status, await response.text())
    if (!(await proves(pairing, url, nonce, response))) return "other-server"
    if (epoch(url) === began) proved.add(url)
    return null
  }

  async function info({ url, timeoutMs }: Candidate): Promise<ConnectionFailure | null> {
    const response = await answer(url, INFO_PATH, timeoutMs)
    if (typeof response === "string") return response
    return response.ok ? null : responseFailure(response.status, response.status === FORBIDDEN ? await response.text() : "")
  }

  function reset() {
    generation += 1
    resets += 1
    proved.clear()
  }

  /** Where a device with no pairing may send its token, since no other address can prove it is the server: where the user's link pointed, and the address whose certificate names the server. */
  function unpairedAdmits(origin: string): boolean {
    return storedPairing(storage).kind === "none" && (origin === storage.getItem(SIGNED_IN_AT) || origin === connectOrigin())
  }

  const admits = (origin: string) => proved.has(origin) || unpairedAdmits(origin)

  return {
    admits,
    vouches: admits,
    proved: (origin) => proved.has(origin),
    generation: () => generation,
    epoch,
    reset,
    moved: () => {
      generation += 1
      for (const origin of proved) if (!overHttps(origin)) proved.delete(origin)
    },
    probe: async (candidate) => {
      const stored = storedPairing(storage)
      if (stored.kind === "unreadable") return "pairing-unreadable"
      if (stored.kind === "paired") return challenge(stored.pairing, candidate).catch(transportFailure)
      return unpairedAdmits(candidate.url) ? info(candidate) : "unpaired-address"
    },
    signedIn: (origin, body) => {
      const pairing = signInPairing(body)
      if (pairing === null) storage.removeItem(PAIRING)
      else storage.setItem(PAIRING, JSON.stringify(pairing))
      storage.setItem(SIGNED_IN_AT, origin)
      reset()
    },
    signedInAt: () => storage.getItem(SIGNED_IN_AT),
    learn: (body) => {
      storage.setItem(PAIRING, JSON.stringify(pairingSchema.parse(body)))
      reset()
    },
    forget: () => {
      storage.removeItem(PAIRING)
      reset()
    },
  }
}

async function answered(send: () => Promise<Response>, signal: AbortSignal | null | undefined): Promise<Response> {
  try {
    return await send()
  } catch (error) {
    if (signal?.aborted === true || error instanceof OtherServer || error instanceof NoAnswer) throw error
    throw new NoAnswer(transportFailure(error))
  }
}

/**
 * `send` behind `trust`: the device token reaches only an address that proved
 * in this wake that it is the paired server, picking one first where the
 * current one has not, and a 401 from any other address throws `OtherServer`
 * rather than signing this device out. A redirect fails as an address that
 * did not prove itself. Where the pick finds no address that answers at all,
 * the request throws `NoAnswer` with the pick's reason, since no other server
 * was there either, and so does a proved address that stops answering, rather
 * than the client's error, which names the address. A sign-in goes where the
 * user's link points, asks for a pairing, and keeps the one its answer carries.
 */
export function guarded(trust: Trust, current: () => string, pick: () => Promise<ConnectionFailure | null>, send: AddressedFetch): Fetch {
  return async (path, init) => {
    if (path === LOGIN_PATH) {
      const at = current()
      const sent = await send(at, path, askingForPairing(init))
      if (isRedirect(sent.status)) throw new OtherServer()
      if (!sent.ok) return sent
      const { text, response } = await reread(sent)
      trust.signedIn(at, parsed(text))
      return response
    }
    const failure = trust.admits(current()) ? null : await pick()
    const at = current()
    if (!trust.admits(at)) throw failure !== null && PASSED_ON.has(failure) ? new NoAnswer(failure) : new OtherServer()
    const response = await answered(() => send(at, path, init), init?.signal)
    if (isRedirect(response.status)) throw new OtherServer()
    if (response.status === UNAUTHORIZED && !trust.vouches(at)) throw new OtherServer()
    return response
  }
}
