const UUID_BYTES = 16
const VERSION_BYTE = 6
const VARIANT_BYTE = 8
const HEX_GROUPS = [4, 2, 2, 2, 6]

/**
 * A random version 4 UUID. `crypto.randomUUID` exists only on a secure
 * origin, which a page served over plain HTTP at an address other than
 * loopback is not, while `getRandomValues` works on any.
 */
export function randomId(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(UUID_BYTES))
  bytes[VERSION_BYTE] = (bytes[VERSION_BYTE]! & 0x0f) | 0x40
  bytes[VARIANT_BYTE] = (bytes[VARIANT_BYTE]! & 0x3f) | 0x80
  const hex = [...bytes].map((byte) => byte.toString(16).padStart(2, "0"))
  let start = 0
  return HEX_GROUPS.map((length) => hex.slice(start, (start += length)).join("")).join("-")
}
