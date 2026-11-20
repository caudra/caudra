import { expect, test } from "bun:test"

import {
  closePayload,
  encodeFrame,
  FrameError,
  INVALID_DATA,
  MESSAGE_TOO_BIG,
  type MessageLimits,
  MessageReader,
  NO_STATUS,
  OPCODE,
  PROTOCOL_ERROR,
  type Received,
  type Sender,
} from "@/transport/frames"

const MASK = new Uint8Array([0x37, 0xfa, 0x21, 0x3d])
const NORMAL_CLOSE = 1000
const GOING_AWAY = 1001
const BYE = "bye"
const SMALL: MessageLimits = { maxMessageBytes: 8, maxFragments: 3 }
const encoder = new TextEncoder()

/** A frame as a server sends it, unmasked, with lengths that fit seven bits. */
function serverFrame(first: number, payload: Uint8Array | string): Uint8Array {
  const bytes = typeof payload === "string" ? encoder.encode(payload) : payload
  return new Uint8Array([first, bytes.length, ...bytes])
}

function readAll(...chunks: Uint8Array[]): Received[] {
  const reader = new MessageReader()
  return chunks.flatMap((chunk) => reader.push(chunk))
}

function refusal(chunks: Uint8Array[], sender: Sender = "server", limits?: MessageLimits): number {
  const reader = new MessageReader(sender, limits)
  try {
    for (const chunk of chunks) reader.push(chunk)
  } catch (error) {
    if (error instanceof FrameError) return error.code
    throw error
  }
  throw new Error("The frames were read without a refusal")
}

test.each([0, 1, 125, 126, 65_535, 65_536, 200_000])("a client's frame of %i bytes reads back as it was sent", (length) => {
  const payload = Uint8Array.from({ length }, (_, index) => index % 251)

  const frame = encodeFrame(OPCODE.binary, payload, MASK)

  expect(frame[1] & 0x80).toBe(0x80)
  expect(new MessageReader("client").push(frame)).toEqual([{ kind: "binary", data: payload }])
})

test("a client frame hides its payload behind the mask", () => {
  const frame = encodeFrame(OPCODE.text, encoder.encode("hello"), MASK)

  expect(frame.subarray(6)).not.toEqual(encoder.encode("hello"))
  expect(new MessageReader("client").push(frame)).toEqual([{ kind: "text", data: "hello" }])
})

test("a masked frame breaks the protocol from a server, and an unmasked one from a client", () => {
  expect(refusal([encodeFrame(OPCODE.text, encoder.encode("x"), MASK)])).toBe(PROTOCOL_ERROR)
  expect(refusal([serverFrame(0x81, "x")], "client")).toBe(PROTOCOL_ERROR)
})

test.each([
  ["a 16-bit length under 126", new Uint8Array([0x82, 126, 0, 125])],
  ["a 64-bit length under 65,536", new Uint8Array([0x82, 127, 0, 0, 0, 0, 0, 0, 0xff, 0xff])],
  ["a 64-bit length with its top bit set", new Uint8Array([0x82, 127, 0x80, 0, 0, 0, 0, 1, 0, 0])],
])("%s breaks the protocol before its payload", (_, header) => {
  expect(refusal([header])).toBe(PROTOCOL_ERROR)
})

test("a control frame over 125 bytes is refused by its header alone", () => {
  expect(refusal([new Uint8Array([0x89, 126, 0, 126])])).toBe(PROTOCOL_ERROR)
})

test("a frame longer than a message may be is refused by its header alone", () => {
  expect(refusal([new Uint8Array([0x82, SMALL.maxMessageBytes + 1])], "server", SMALL)).toBe(MESSAGE_TOO_BIG)
})

test("fragments that add up past a message's limit are refused by the header that passes it", () => {
  const frames = [serverFrame(0x02, "12345"), serverFrame(0x00, "678"), new Uint8Array([0x80, 1])]

  expect(refusal(frames, "server", SMALL)).toBe(MESSAGE_TOO_BIG)
})

test("a message in more fragments than allowed is refused, empty ones too", () => {
  const empty = serverFrame(0x00, "")
  const frames = [serverFrame(0x01, ""), ...Array.from({ length: SMALL.maxFragments }, () => empty)]

  expect(refusal(frames, "server", SMALL)).toBe(MESSAGE_TOO_BIG)
})

test("a message within its limits arrives whole", () => {
  const frames = [serverFrame(0x01, "1234"), serverFrame(0x00, ""), serverFrame(0x80, "5678")]
  const reader = new MessageReader("server", SMALL)

  expect(frames.flatMap((frame) => reader.push(frame))).toEqual([{ kind: "text", data: "12345678" }])
})

test("a message read a byte at a time arrives whole once its last byte does", () => {
  const frame = serverFrame(0x81, "split across chunks")
  const reader = new MessageReader()

  const before = [...frame.subarray(0, -1)].flatMap((byte) => reader.push(new Uint8Array([byte])))

  expect(before).toEqual([])
  expect(reader.push(frame.subarray(-1))).toEqual([{ kind: "text", data: "split across chunks" }])
})

test("a ping between the fragments of a message arrives before the message", () => {
  const received = readAll(serverFrame(0x01, "first "), serverFrame(0x89, "ping"), serverFrame(0x80, "second"))

  expect(received).toEqual([
    { kind: "ping", payload: encoder.encode("ping") },
    { kind: "text", data: "first second" },
  ])
})

test.each([
  [closePayload(GOING_AWAY, BYE), GOING_AWAY, BYE],
  [closePayload(), NO_STATUS, ""],
])("a close frame says its code and reason", (payload, code, reason) => {
  expect(readAll(serverFrame(0x88, payload))).toEqual([{ kind: "close", code, reason }])
})

test("a client's close frame names its code", () => {
  const frame = encodeFrame(OPCODE.close, closePayload(NORMAL_CLOSE, BYE), MASK)

  expect(new MessageReader("client").push(frame)).toEqual([{ kind: "close", code: NORMAL_CLOSE, reason: BYE }])
})

test.each([1000, 1003, 1007, 1011, 1014, 3000, 4999])("a close frame may carry code %i", (code) => {
  expect(readAll(serverFrame(0x88, closePayload(code)))).toEqual([{ kind: "close", code, reason: "" }])
})

test.each([0, 999, 1004, 1005, 1006, 1015, 2999, 5000])("a close frame with code %i breaks the protocol", (code) => {
  expect(refusal([serverFrame(0x88, closePayload(code))])).toBe(PROTOCOL_ERROR)
})

test.each([
  ["a reserved bit", [serverFrame(0xc1, "x")], PROTOCOL_ERROR],
  ["a fragmented ping", [serverFrame(0x09, "x")], PROTOCOL_ERROR],
  ["a continuation of nothing", [serverFrame(0x80, "x")], PROTOCOL_ERROR],
  ["a message inside another", [serverFrame(0x01, "x"), serverFrame(0x81, "y")], PROTOCOL_ERROR],
  ["an unknown opcode", [serverFrame(0x83, "x")], PROTOCOL_ERROR],
  ["half a close code", [serverFrame(0x88, new Uint8Array([3]))], PROTOCOL_ERROR],
  ["text that is not UTF-8", [serverFrame(0x81, new Uint8Array([0xc3, 0x28]))], INVALID_DATA],
])("%s breaks the protocol", (_, frames, code) => {
  expect(refusal(frames)).toBe(code)
})
