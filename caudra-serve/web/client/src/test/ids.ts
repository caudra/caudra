import type { NodeId } from "../lib/node"

const TYPEID_ALPHABET = "0123456789abcdefghjkmnpqrstvwxyz"
const NODE_BODY_CHARS = 26
const CHAR_BITS = 5

/** A message id as the server and this page mint them: `msg_` and a TypeID body. */
export const MESSAGE_ID = /^msg_[0-7][0-9a-hjkmnp-tv-z]{25}$/

/** A valid node id named after `name`, of at most 13 ASCII characters, each spelled as two TypeID characters, so
 * another name gets another id, and ids sort as their names do. */
export function testNodeId(name: string): NodeId {
  const body = [...name].map((char) => TYPEID_ALPHABET[char.charCodeAt(0) >> CHAR_BITS]! + TYPEID_ALPHABET[char.charCodeAt(0) % TYPEID_ALPHABET.length]!).join("")
  return `node_${body.padEnd(NODE_BODY_CHARS, "0")}` as NodeId
}
