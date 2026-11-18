import { expect, test } from "bun:test"

import { fromBase64, toBase64 } from "@/lib/base64"

const LONGER_THAN_A_CHUNK = 0x8000 * 2 + 5

test("every byte value survives the round trip", () => {
  const bytes = Uint8Array.from({ length: 256 }, (_, index) => index)
  expect(fromBase64(toBase64(bytes))).toEqual(bytes)
})

test("bytes longer than one chunk round-trip whole", () => {
  const bytes = Uint8Array.from({ length: LONGER_THAN_A_CHUNK }, (_, index) => index % 251)
  expect(fromBase64(toBase64(bytes))).toEqual(bytes)
})

test("base64 matches the standard encoding", () => {
  expect(toBase64(new TextEncoder().encode("caudra ✓"))).toBe(Buffer.from("caudra ✓").toString("base64"))
})
