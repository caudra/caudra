/** Lowercase Crockford base32, the TypeID alphabet. */
const TYPEID_ALPHABET = "0123456789abcdefghjkmnpqrstvwxyz"
const TYPEID_LENGTH = 26
const BITS_PER_CHAR = 5n
const CHAR_MASK = 0b1_1111n
const BASE58_ALPHABET = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"
const ID_BYTES = 16
const BITS_PER_BYTE = 8n
const BYTE_MASK = 0xffn
const COUNTER_BITS = 74n
const COUNTER_LIMIT = 1n << COUNTER_BITS
const RAND_B_BITS = 62n
const RAND_A_MASK = (1n << 12n) - 1n
const RAND_B_MASK = (1n << RAND_B_BITS) - 1n
const TIMESTAMP_SHIFT = 80n
const VERSION_SHIFT = 76n
const RAND_A_SHIFT = 64n
const UUID_V7 = 7n
const RFC4122_VARIANT = 2n
export const PREFIX_SEPARATOR = "_"
const SESSION_PREFIX = "ses"
export const MESSAGE_PREFIX = "msg"
export const MESSAGE_ID_PATTERN = /^msg_[0-7][0-9a-hjkmnp-tv-z]{25}$/
const CHILD_SEPARATOR = "/"
const TASK_PREFIX = "tsk"
/** Lowercase letters and digits in words joined by single hyphens. */
const SLUG = /^[a-z0-9]+(?:-[a-z0-9]+)*$/

let lastMs = -1
let lastCounter = 0n

function bigFrom(bytes: Uint8Array): bigint {
  let value = 0n
  for (const byte of bytes) value = (value << BITS_PER_BYTE) | BigInt(byte)
  return value
}

function bytesFrom(value: bigint): Uint8Array {
  const bytes = new Uint8Array(ID_BYTES)
  for (let index = ID_BYTES - 1; index >= 0; index--) {
    bytes[index] = Number(value & BYTE_MASK)
    value >>= BITS_PER_BYTE
  }
  return bytes
}

/** The TypeID body of sixteen bytes: 26 characters that sort as the bytes do. */
export function typeIdBody(bytes: Uint8Array): string {
  const value = bigFrom(bytes)
  let body = ""
  for (let index = TYPEID_LENGTH - 1; index >= 0; index--) {
    body += TYPEID_ALPHABET[Number((value >> (BigInt(index) * BITS_PER_CHAR)) & CHAR_MASK)]
  }
  return body
}

/** A UUIDv7 that sorts after every one this page made before: one in the
 * same millisecond counts on from the last in its 74 random bits. */
export function uuidV7(now = Date.now(), random = crypto.getRandomValues(new Uint8Array(ID_BYTES))): Uint8Array {
  let counter = bigFrom(random) % COUNTER_LIMIT
  if (now <= lastMs) {
    now = lastMs
    counter = lastCounter + 1n
    if (counter === COUNTER_LIMIT) {
      now += 1
      counter = 0n
    }
  }
  lastMs = now
  lastCounter = counter
  const randA = (counter >> RAND_B_BITS) & RAND_A_MASK
  const randB = counter & RAND_B_MASK
  return bytesFrom(
    (BigInt(now) << TIMESTAMP_SHIFT) | (UUID_V7 << VERSION_SHIFT) | (randA << RAND_A_SHIFT) | (RFC4122_VARIANT << RAND_B_BITS) | randB
  )
}

/** A new `<prefix>_<TypeID>` id, as the server mints them. */
export function newPrefixedId(prefix: string): string {
  return `${prefix}${PREFIX_SEPARATOR}${typeIdBody(uuidV7())}`
}

/** The creation time of a message's UUIDv7, or null for another id format. */
export function messageCreatedAt(id: string): number | null {
  if (!id.startsWith(`${MESSAGE_PREFIX}${PREFIX_SEPARATOR}`)) return null
  const body = id.slice(MESSAGE_PREFIX.length + PREFIX_SEPARATOR.length)
  if (body.length !== TYPEID_LENGTH || body[0] > "7") return null
  let value = 0n
  for (const char of body) {
    const digit = TYPEID_ALPHABET.indexOf(char)
    if (digit < 0) return null
    value = (value << BITS_PER_CHAR) | BigInt(digit)
  }
  if (((value >> VERSION_SHIFT) & 0xfn) !== UUID_V7 || ((value >> RAND_B_BITS) & 3n) !== RFC4122_VARIANT) return null
  return Number(value >> TIMESTAMP_SHIFT)
}

/** The sixteen bytes a bare base58 id from before ids had prefixes stands
 * for, or null when `id` is no such id. */
export function legacyIdBytes(id: string): Uint8Array | null {
  let value = 0n
  let zeros = 0
  for (const char of id) {
    const digit = BASE58_ALPHABET.indexOf(char)
    if (digit < 0) return null
    if (value === 0n && digit === 0) zeros++
    value = value * 58n + BigInt(digit)
  }
  let length = zeros
  for (let rest = value; rest > 0n; rest >>= BITS_PER_BYTE) length++
  return length === ID_BYTES ? bytesFrom(value) : null
}

/** `id` as the server spells it now when it is a bare base58 id, else null. */
export function prefixedLegacyId(prefix: string, id: string): string | null {
  const bytes = legacyIdBytes(id)
  return bytes === null ? null : `${prefix}${PREFIX_SEPARATOR}${typeIdBody(bytes)}`
}

/** A task id from before ids had prefixes, a slug or a bare base58 id,
 * spelled as the server spells it now. Anything else comes back as is. */
export function currentTaskId(id: string): string {
  const bare = !id.includes(PREFIX_SEPARATOR) && (SLUG.test(id) || legacyIdBytes(id) !== null)
  return bare ? `${TASK_PREFIX}${PREFIX_SEPARATOR}${id}` : id
}

/** A session id, or a child's `<parent>/<subagent>`, with a bare base58
 * parent and a bare subagent id spelled as the server spells them now.
 * Anything else comes back as is. */
export function currentSessionId(id: string): string {
  const slash = id.indexOf(CHILD_SEPARATOR)
  if (slash < 0) return prefixedLegacyId(SESSION_PREFIX, id) ?? id
  const parent = id.slice(0, slash)
  return `${prefixedLegacyId(SESSION_PREFIX, parent) ?? parent}${CHILD_SEPARATOR}${currentTaskId(id.slice(slash + 1))}`
}
