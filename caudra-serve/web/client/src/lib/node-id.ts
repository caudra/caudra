import { fromBase64 } from "./base64"
import type { NodeId } from "./node"
import { PREFIX_SEPARATOR, typeIdBody } from "./typeid"

const NODE_PREFIX = `node${PREFIX_SEPARATOR}`
const CANONICAL_SOURCE = `${NODE_PREFIX}[0-7][0-9a-hjkmnp-tv-z]{25}`
/** A key fingerprint, as node ids once were: 32 bytes of unpadded base64url, so the last character ends in two zero bits. */
const LEGACY_SOURCE = "[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048]"
const LEGACY = new RegExp(`^${LEGACY_SOURCE}$`)
const ID_BYTES = 16
const SHORT_BODY = 8
const KEY_SEPARATOR = "/"

/** `self`, a node id, or a node id in the fingerprint form it once had. */
export const NODE_ID_SOURCE = `(?:self|${CANONICAL_SOURCE}|${LEGACY_SOURCE})`
export const NODE_ID = new RegExp(`^${NODE_ID_SOURCE}$`)

/** The node id a key fingerprint stands for: the first 16 bytes of the fingerprint. */
export function legacyNodeId(fingerprint: string): string {
  const bytes = fromBase64(`${fingerprint.replaceAll("-", "+").replaceAll("_", "/")}=`)
  return `${NODE_PREFIX}${typeIdBody(bytes.subarray(0, ID_BYTES))}`
}

/** `value` in the one form the page keeps node ids in: a fingerprint as its node id, anything else unchanged. */
export function canonicalNodeId(value: string): string {
  return LEGACY.test(value) ? legacyNodeId(value) : value
}

/** `key`, a saved key that starts with a node id and a slash, with that node id in its canonical form. */
export function canonicalNodeKey(key: string): string {
  const end = key.indexOf(KEY_SEPARATOR)
  return end < 0 ? key : `${canonicalNodeId(key.slice(0, end))}${key.slice(end)}`
}

/** `value` as a node id in its canonical form, or null when it names no node. */
export function parseNodeId(value: string): NodeId | null {
  return NODE_ID.test(value) ? (canonicalNodeId(value) as NodeId) : null
}

/** The start of a node's id, enough to tell it apart where no label names it. */
export function shortNodeId(node: string): string {
  const id = canonicalNodeId(node)
  return id.startsWith(NODE_PREFIX) ? `${id.slice(0, NODE_PREFIX.length + SHORT_BODY)}…` : id
}
