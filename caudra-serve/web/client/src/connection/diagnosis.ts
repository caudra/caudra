export const CONNECTION_NOTES = {
  tls: "The secure connection failed. If you just ran caudra connect, wait a few minutes for the certificate and try again.",
  origin: "The server refused the request's Origin. Use the address in a fresh pairing link or check [serve] allowed_origins on the computer.",
  "signed-out": "This device is signed out. Pair again with a new link from the computer.",
  timeout: "The server took too long to answer. Check your connection and try again.",
  unreachable: "Caudra could not reach the server. Check your network and that Caudra is running on the computer.",
} as const

export type ConnectionFailure = keyof typeof CONNECTION_NOTES

const FOREIGN_ORIGIN = "Only a page this server served, or one [serve] allowed_origins lists, may do this"
const TLS_ERROR = /certificate|certpath|cert_|ssl|tls|trust anchor|secure connection/i
const PRIORITY: Record<ConnectionFailure, number> = { unreachable: 0, timeout: 1, tls: 2, origin: 2, "signed-out": 3 }

export function bestFailure(first: ConnectionFailure, other: ConnectionFailure): ConnectionFailure {
  return PRIORITY[other] > PRIORITY[first] ? other : first
}

export function responseFailure(status: number, body: string): ConnectionFailure {
  if (status === 403 && body.trim() === FOREIGN_ORIGIN) return "origin"
  return status === 401 ? "signed-out" : "unreachable"
}

export function transportFailure(error: unknown): ConnectionFailure {
  const text = error instanceof Error ? `${error.name}: ${error.message} ${error.cause ?? ""}` : String(error)
  if (/timed?\s*out/i.test(text)) return "timeout"
  return TLS_ERROR.test(text) ? "tls" : "unreachable"
}
