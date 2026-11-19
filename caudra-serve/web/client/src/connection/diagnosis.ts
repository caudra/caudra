export const CONNECTION_NOTES = {
  tls: "The secure connection failed. If you just ran caudra connect, wait a few minutes for the certificate and try again.",
  origin: "The server refused the request's Origin. Use the address in a fresh pairing link or check [serve] allowed_origins on the computer.",
  "signed-out": "This device is signed out. Pair again with a new link from the computer.",
  "other-server": "The server at this address did not prove it is the one this device paired with. Join the network the computer is on, or pair again with a new link.",
  "unvouched-origin": "The server answers at this address through a port forward, so it cannot tell the address is its own. Add the address to [serve] allowed_origins on the computer, then try again.",
  "unpaired-address": "This device uses only the address it signed in at, because the server gave it no way to check its other addresses. Update caudra serve on the computer if it is old, then pair again with a new link.",
  "pairing-unreadable": "This device cannot read what it kept to check the server. Pair again with a new link from the computer.",
  "pairing-unavailable": "The server cannot open its pairing key, so this device cannot pair with it or check it. The terminal running caudra serve says which file or directory to fix. Fix it, then restart the server.",
  timeout: "The server took too long to answer. Check your connection and try again.",
  unreachable: "Caudra could not reach the server. Check your network and that Caudra is running on the computer.",
} as const

export type ConnectionFailure = keyof typeof CONNECTION_NOTES

/** The reason a server gives for a challenge from an origin its connection does not vouch for. */
export const UNVOUCHED_ORIGIN = "unvouched_origin"
/** The reason a server without its pairing key gives a device that needs it. */
export const PAIRING_UNAVAILABLE = "pairing_unavailable"
const SERVICE_UNAVAILABLE = 503
const FOREIGN_ORIGIN = "Only a page this server served, or one [serve] allowed_origins lists, may do this"
const TLS_ERROR = /certificate|certpath|cert_|ssl|tls|trust anchor|secure connection/i
const PRIORITY: Record<ConnectionFailure, number> = {
  unreachable: 0,
  timeout: 1,
  tls: 2,
  origin: 2,
  "other-server": 2,
  "unvouched-origin": 2,
  "unpaired-address": 2,
  "pairing-unreadable": 3,
  "pairing-unavailable": 3,
  "signed-out": 3,
}

/** What a request throws instead of reaching an address that did not prove it is the paired server, or instead of the 401 such an address answered. */
export class OtherServer extends Error {
  constructor() {
    super(CONNECTION_NOTES["other-server"])
    this.name = "OtherServer"
  }
}

/** What a request throws where no address of the paired server answered at all, with the reason the probes gave. */
export class NoAnswer extends Error {
  readonly failure: ConnectionFailure

  constructor(failure: ConnectionFailure) {
    super(CONNECTION_NOTES[failure])
    this.name = "NoAnswer"
    this.failure = failure
  }
}

export function bestFailure(first: ConnectionFailure, other: ConnectionFailure): ConnectionFailure {
  return PRIORITY[other] > PRIORITY[first] ? other : first
}

function refusalReason(body: string): unknown {
  try {
    const parsed: unknown = JSON.parse(body)
    return typeof parsed === "object" && parsed !== null && "reason" in parsed ? parsed.reason : null
  } catch {
    return null
  }
}

export function responseFailure(status: number, body: string): ConnectionFailure {
  if (status === 403 && body.trim() === FOREIGN_ORIGIN) return "origin"
  if (status === 403 && refusalReason(body) === UNVOUCHED_ORIGIN) return "unvouched-origin"
  if (status === SERVICE_UNAVAILABLE && refusalReason(body) === PAIRING_UNAVAILABLE) return "pairing-unavailable"
  return status === 401 ? "signed-out" : "unreachable"
}

export function transportFailure(error: unknown): ConnectionFailure {
  if (error instanceof OtherServer) return "other-server"
  if (error instanceof NoAnswer) return error.failure
  const text = error instanceof Error ? `${error.name}: ${error.message} ${error.cause ?? ""}` : String(error)
  if (/timed?\s*out/i.test(text)) return "timeout"
  return TLS_ERROR.test(text) ? "tls" : "unreachable"
}
