import { CONNECTION_NOTES, type ConnectionFailure } from "@/connection/diagnosis"
import { CONNECT_DOMAIN, type AddressKind } from "~/servers/address"

const DIRECT_TLS = "The secure connection failed. Check the server address and its TLS settings."

export function pairingFailureNote(failure: ConnectionFailure, origin: string): string {
  const url = new URL(origin)
  return mobileConnectionNote(failure, url.protocol === "https:" && url.hostname.endsWith(CONNECT_DOMAIN) ? "connect" : undefined)
}

export function mobileConnectionNote(failure: ConnectionFailure, kind?: AddressKind): string {
  return failure === "tls" && kind !== "connect" ? DIRECT_TLS : CONNECTION_NOTES[failure]
}
