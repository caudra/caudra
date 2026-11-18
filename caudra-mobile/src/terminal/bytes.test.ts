import { expect, test } from "bun:test"

import { binaryBytes, fromBase64, toBase64 } from "./bytes"

const LONGER_THAN_A_CHUNK = 0x8000 * 2 + 5

test("every byte value survives the round trip", () => {
  const bytes = Uint8Array.from({ length: 256 }, (_, index) => index)
  expect(fromBase64(toBase64(bytes))).toEqual(bytes)
})

test("output longer than one chunk round-trips whole", () => {
  const bytes = Uint8Array.from({ length: LONGER_THAN_A_CHUNK }, (_, index) => index % 251)
  expect(fromBase64(toBase64(bytes))).toEqual(bytes)
})

test("base64 matches the standard encoding", () => {
  expect(toBase64(new TextEncoder().encode("caudra ✓"))).toBe(Buffer.from("caudra ✓").toString("base64"))
})

test("xterm's binary strings become one byte per character", () => {
  expect(binaryBytes("\x1b[M\xff")).toEqual(Uint8Array.from([0x1b, 0x5b, 0x4d, 0xff]))
})
