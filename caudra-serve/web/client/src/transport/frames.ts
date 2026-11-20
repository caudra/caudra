/** WebSocket frames (RFC 6455) as a WebTransport stream carries them, for
 * the server's socket routes, which speak WebSocket whatever carries it. */

export const OPCODE = { continuation: 0x0, text: 0x1, binary: 0x2, close: 0x8, ping: 0x9, pong: 0xa } as const
export type Opcode = (typeof OPCODE)[keyof typeof OPCODE]

/** No status code in a close frame, which the frame never carries itself. */
export const NO_STATUS = 1005
export const PROTOCOL_ERROR = 1002
export const INVALID_DATA = 1007
export const MESSAGE_TOO_BIG = 1009
/** The most a close frame's reason takes, as a WebSocket's `close` allows. */
export const MAX_REASON_BYTES = 123
/** The largest message a server's frames may add up to, past any it sends. */
export const MAX_MESSAGE_BYTES = 64 * 1024 * 1024
/** The most frames one message may arrive in. */
export const MAX_FRAGMENTS = 1024

const FIN = 0x80
const RESERVED = 0x70
const OPCODE_BITS = 0x0f
const MASKED = 0x80
const LENGTH_BITS = 0x7f
const LENGTH_16 = 126
const LENGTH_64 = 127
const SMALLEST_LENGTH_64 = 0x1_0000
const MASK_BYTES = 4
const MAX_CONTROL_PAYLOAD = 125
const CONTROL_OPCODES = 0x8
/** Close codes a peer may send (RFC 6455 section 7.4 and the IANA registry). */
const SENDABLE_CODES: readonly (readonly [number, number])[] = [[1000, 1003], [1007, 1014], [3000, 4999]]

/** Whether a close frame may carry `code`. */
export function sendableCode(code: number): boolean {
  return SENDABLE_CODES.some(([low, high]) => code >= low && code <= high)
}

/** A frame or a message the peer sent, which breaks the protocol, and the
 * close code that says why. */
export class FrameError extends Error {
  readonly code: number

  constructor(message: string, code: number) {
    super(message)
    this.code = code
  }
}

export type Received =
  | { kind: "text"; data: string }
  | { kind: "binary"; data: Uint8Array<ArrayBuffer> }
  | { kind: "ping"; payload: Uint8Array<ArrayBuffer> }
  | { kind: "pong" }
  | { kind: "close"; code: number; reason: string }

/** One final frame of `opcode`, masked with `mask` as a client masks each. */
export function encodeFrame(opcode: Opcode, payload: Uint8Array, mask: Uint8Array): Uint8Array<ArrayBuffer> {
  const length = payload.length
  const extended = length < LENGTH_16 ? 0 : length <= 0xffff ? 2 : 8
  const header = 2 + extended
  const frame = new Uint8Array(header + MASK_BYTES + length)
  frame[0] = FIN | opcode
  const view = new DataView(frame.buffer)
  if (extended === 0) {
    frame[1] = MASKED | length
  } else if (extended === 2) {
    frame[1] = MASKED | LENGTH_16
    view.setUint16(2, length)
  } else {
    frame[1] = MASKED | LENGTH_64
    view.setBigUint64(2, BigInt(length))
  }
  frame.set(mask.subarray(0, MASK_BYTES), header)
  const start = header + MASK_BYTES
  for (let index = 0; index < length; index++) {
    frame[start + index] = payload[index] ^ mask[index % MASK_BYTES]
  }
  return frame
}

/** The payload of a close frame with `code` and `reason`, or none without a
 * code. */
export function closePayload(code?: number, reason = ""): Uint8Array<ArrayBuffer> {
  if (code === undefined) return new Uint8Array(0)
  const text = new TextEncoder().encode(reason)
  const payload = new Uint8Array(2 + text.length)
  new DataView(payload.buffer).setUint16(0, code)
  payload.set(text, 2)
  return payload
}

/** Bytes as they arrive, in chunks, taken from the front. */
class ByteQueue {
  private chunks: Uint8Array[] = []
  private offset = 0
  length = 0

  push(chunk: Uint8Array) {
    if (chunk.length === 0) return
    this.chunks.push(chunk)
    this.length += chunk.length
  }

  /** The byte `index` bytes from the front. */
  at(index: number): number {
    let position = index + this.offset
    for (const chunk of this.chunks) {
      if (position < chunk.length) return chunk[position]
      position -= chunk.length
    }
    throw new RangeError("Read past the bytes received")
  }

  take(count: number): Uint8Array<ArrayBuffer> {
    const taken = new Uint8Array(count)
    let filled = 0
    while (filled < count) {
      const chunk = this.chunks[0]
      const part = Math.min(count - filled, chunk.length - this.offset)
      taken.set(chunk.subarray(this.offset, this.offset + part), filled)
      filled += part
      this.offset += part
      if (this.offset === chunk.length) {
        this.chunks.shift()
        this.offset = 0
      }
    }
    this.length -= count
    return taken
  }
}

interface Frame {
  fin: boolean
  opcode: number
  payload: Uint8Array<ArrayBuffer>
}

function concat(parts: Uint8Array[]): Uint8Array<ArrayBuffer> {
  const joined = new Uint8Array(parts.reduce((total, part) => total + part.length, 0))
  let offset = 0
  for (const part of parts) {
    joined.set(part, offset)
    offset += part.length
  }
  return joined
}

/** Who sent the frames a reader reads: a client masks each, a server none. */
export type Sender = "server" | "client"

export interface MessageLimits {
  maxMessageBytes: number
  maxFragments: number
}

const SERVER_LIMITS: MessageLimits = { maxMessageBytes: MAX_MESSAGE_BYTES, maxFragments: MAX_FRAGMENTS }

/** Reads the messages a peer sends, from the bytes of its stream in
 * whatever chunks they arrive, holding no more of a message than
 * `limits` let it grow to. */
export class MessageReader {
  private readonly bytes = new ByteQueue()
  private fragments: Uint8Array[] | null = null
  private fragmentBytes = 0
  private fragmented: number = OPCODE.text
  private readonly decoder = new TextDecoder("utf-8", { fatal: true })
  private readonly sender: Sender
  private readonly limits: MessageLimits

  constructor(sender: Sender = "server", limits: MessageLimits = SERVER_LIMITS) {
    this.sender = sender
    this.limits = limits
  }

  /** The messages `chunk` completes, in order. Throws a [`FrameError`] at
   * the first frame that breaks the protocol. */
  push(chunk: Uint8Array): Received[] {
    this.bytes.push(chunk)
    const received: Received[] = []
    for (let frame = this.frame(); frame; frame = this.frame()) {
      const message = this.message(frame)
      if (message) received.push(message)
    }
    return received
  }

  private frame(): Frame | null {
    const bytes = this.bytes
    if (bytes.length < 2) return null
    const first = bytes.at(0)
    const second = bytes.at(1)
    if (first & RESERVED) throw new FrameError("A frame set a reserved bit", PROTOCOL_ERROR)
    const masked = (second & MASKED) !== 0
    if (masked !== (this.sender === "client")) {
      throw new FrameError(masked ? "A server masked a frame" : "A client sent a frame unmasked", PROTOCOL_ERROR)
    }
    let length = second & LENGTH_BITS
    let header = 2
    if (length === LENGTH_16) {
      if (bytes.length < 4) return null
      length = (bytes.at(2) << 8) | bytes.at(3)
      header = 4
      if (length < LENGTH_16) throw new FrameError("A frame's length takes more bytes than it needs", PROTOCOL_ERROR)
    } else if (length === LENGTH_64) {
      if (bytes.length < 10) return null
      let long = 0
      for (let index = 2; index < 10; index++) long = long * 256 + bytes.at(index)
      if (!Number.isSafeInteger(long)) throw new FrameError("A frame is too long", PROTOCOL_ERROR)
      if (long < SMALLEST_LENGTH_64) throw new FrameError("A frame's length takes more bytes than it needs", PROTOCOL_ERROR)
      length = long
      header = 10
    }
    const fin = (first & FIN) !== 0
    const opcode = first & OPCODE_BITS
    this.admit(fin, opcode, length)
    const mask = masked ? MASK_BYTES : 0
    if (bytes.length < header + mask + length) return null
    bytes.take(header)
    const key = bytes.take(mask)
    const payload = bytes.take(length)
    for (let index = 0; masked && index < length; index++) payload[index] ^= key[index % MASK_BYTES]
    return { fin, opcode, payload }
  }

  /** Refuses a frame by its header, before its payload is held. */
  private admit(fin: boolean, opcode: number, length: number) {
    if (opcode >= CONTROL_OPCODES) {
      if (!fin || length > MAX_CONTROL_PAYLOAD) {
        throw new FrameError("A control frame is fragmented or too long", PROTOCOL_ERROR)
      }
      return
    }
    const held = opcode === OPCODE.continuation ? this.fragmentBytes : 0
    if (held + length > this.limits.maxMessageBytes) throw new FrameError("A message is too big", MESSAGE_TOO_BIG)
  }

  private message({ fin, opcode, payload }: Frame): Received | null {
    if (opcode >= CONTROL_OPCODES) {
      switch (opcode) {
        case OPCODE.close: return this.close(payload)
        case OPCODE.ping: return { kind: "ping", payload }
        case OPCODE.pong: return { kind: "pong" }
        default: throw new FrameError(`Unknown control opcode ${opcode}`, PROTOCOL_ERROR)
      }
    }
    if (opcode === OPCODE.continuation) {
      if (!this.fragments) throw new FrameError("A continuation frame continues no message", PROTOCOL_ERROR)
      if (this.fragments.length >= this.limits.maxFragments) {
        throw new FrameError("A message arrived in too many frames", MESSAGE_TOO_BIG)
      }
      this.fragments.push(payload)
      this.fragmentBytes += payload.length
    } else if (opcode === OPCODE.text || opcode === OPCODE.binary) {
      if (this.fragments) throw new FrameError("A message started inside another", PROTOCOL_ERROR)
      this.fragments = [payload]
      this.fragmentBytes = payload.length
      this.fragmented = opcode
    } else {
      throw new FrameError(`Unknown data opcode ${opcode}`, PROTOCOL_ERROR)
    }
    if (!fin) return null
    const data = concat(this.fragments)
    this.fragments = null
    this.fragmentBytes = 0
    return this.fragmented === OPCODE.text ? { kind: "text", data: this.text(data) } : { kind: "binary", data }
  }

  private close(payload: Uint8Array<ArrayBuffer>): Received {
    if (payload.length === 0) return { kind: "close", code: NO_STATUS, reason: "" }
    if (payload.length === 1) throw new FrameError("A close frame has half a status code", PROTOCOL_ERROR)
    const code = new DataView(payload.buffer).getUint16(0)
    if (!sendableCode(code)) throw new FrameError(`A close frame carries code ${code}`, PROTOCOL_ERROR)
    return { kind: "close", code, reason: this.text(payload.subarray(2)) }
  }

  private text(bytes: Uint8Array): string {
    try {
      return this.decoder.decode(bytes)
    } catch {
      throw new FrameError("A text message is not UTF-8", INVALID_DATA)
    }
  }
}
