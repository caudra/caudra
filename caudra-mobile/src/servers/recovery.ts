import { CONNECTION_NOTES, type ConnectionFailure } from "@/connection/diagnosis"
import { CONNECT_DOMAIN, type AddressKind } from "~/servers/address"

const DIRECT_TLS = "The secure connection failed. Check the server address and its TLS settings."
export const CONNECT_TLS =
  "The secure connection failed. If you just ran caudra connect, wait a few minutes for the certificate. If the address changed, such as after caudra connect rotate, the app learns the new one the next time it reaches the server over the LAN or Tailscale. Otherwise, pair again with a new link."

export function pairingFailureNote(failure: ConnectionFailure, origin: string): string {
  const url = new URL(origin)
  const connect = url.protocol === "https:" && url.hostname.endsWith(CONNECT_DOMAIN)
  return failure === "tls" && !connect ? DIRECT_TLS : CONNECTION_NOTES[failure]
}

export function mobileConnectionNote(failure: ConnectionFailure, kind?: AddressKind): string {
  if (failure !== "tls") return CONNECTION_NOTES[failure]
  return kind === "connect" ? CONNECT_TLS : DIRECT_TLS
}
