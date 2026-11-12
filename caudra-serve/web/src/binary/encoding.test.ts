import { expect, test } from "bun:test"

import { bomEncoding, decode, defaultEncoding, MAX_TEXT_BYTES, readableAsText, type Encoding } from "./encoding"
import type { BinarySideInfo, BinarySource } from "./source"

const bytes = (...values: number[]) => new Uint8Array(values)
const LATIN1_CAFE = bytes(0x63, 0x61, 0x66, 0xe9)
const C1_CONTROL = 0x80

test.each([
  ["UTF-8 BOM", bytes(0xef, 0xbb, 0xbf, 0x41), "utf-8"],
  ["UTF-16LE BOM", bytes(0xff, 0xfe, 0x41, 0), "utf-16le"],
  ["UTF-16BE BOM", bytes(0xfe, 0xff, 0, 0x41), "utf-16be"],
  ["no BOM", bytes(0x41, 0x42), null],
  ["a short prefix", bytes(0xff), null],
] as const)("%s names its encoding", (_, given, expected) => {
  expect(bomEncoding(given)).toBe(expected)
})

test.each([
  ["a UTF-16LE BOM", bytes(0xff, 0xfe, 0x41, 0), "utf-16le"],
  ["a UTF-16BE BOM", bytes(0xfe, 0xff, 0, 0x41), "utf-16be"],
  ["valid UTF-8", new TextEncoder().encode("café"), "utf-8"],
  ["Latin-1 bytes", LATIN1_CAFE, "windows-1252"],
  ["nothing", bytes(), "utf-8"],
] as const)("%s preselects its encoding", (_, given, expected) => {
  expect(defaultEncoding(given)).toBe(expected)
})

test.each<[Encoding, Uint8Array, string]>([
  ["utf-8", new TextEncoder().encode("café"), "café"],
  ["utf-8", LATIN1_CAFE, "caf\uFFFD"],
  ["utf-16le", bytes(0xff, 0xfe, 0x68, 0, 0x69, 0), "hi"],
  ["utf-16be", bytes(0xfe, 0xff, 0, 0x68, 0, 0x69), "hi"],
  ["windows-1252", bytes(C1_CONTROL), "€"],
  ["iso-8859-1", bytes(C1_CONTROL), "\u0080"],
  ["iso-8859-1", LATIN1_CAFE, "café"],
])("decodes %s", (encoding, given, expected) => {
  expect(decode(given, encoding)).toBe(expected)
})

const side = (size: number | null): BinarySideInfo => ({ size, kind: "application/octet-stream" })
const source = (old: BinarySideInfo | null, next: BinarySideInfo | null, read = true): BinarySource => ({
  path: "data.bin", side: name => name === "old" ? old : next, url: async () => "",
  ...read && { read: async () => new Uint8Array() },
})

test.each([
  ["both sides under the cap", source(side(1), side(MAX_TEXT_BYTES)), true],
  ["an added file", source(null, side(1)), true],
  ["a side over the cap", source(side(1), side(MAX_TEXT_BYTES + 1)), false],
  ["a side of unknown size", source(side(null), side(1)), false],
  ["no reader", source(side(1), side(1), false), false],
] as const)("%s reads as text: %p", (_, given, expected) => {
  expect(readableAsText(given)).toBe(expected)
})

test("ISO-8859-1 decodes more bytes than one call takes", () => {
  const large = new Uint8Array(100_000).fill(0xe9)
  expect(decode(large, "iso-8859-1")).toBe("é".repeat(large.length))
})
