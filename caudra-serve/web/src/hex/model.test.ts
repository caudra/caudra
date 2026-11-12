import { expect, mock, spyOn, test } from "bun:test"
import { DEVICE_TOKEN } from "@/store/shell"
import { CHUNK_SIZE, INVALID_UTF8, MISSING_VALUE, chunkRange, chunksFor, clampOffset, encodeSelection, formatOffset, formatRow, inspect, parseOffset, printable } from "./model"
import { ChunkCache, RANGE_FAILED, SHORT_READ, bytesSource, rangeSource, readSelection, type HexSource } from "./source"

const FILE_URL = "/api/files/bytes"
const inspection = (bytes: Uint8Array, little = true) => Object.fromEntries(inspect(bytes, little).map(item => [item.type, item.value]))

test("row formatting preserves offsets, padded hex and printable ASCII", () => {
  expect(formatRow(new Uint8Array([0, 0x41, 0xff]), 16, 19)).toEqual({ offset: "00000010", hex: "00 41 FF", ascii: "·A·" })
  expect(formatOffset(0x100000000, 0x100000001)).toBe("100000000")
  expect(formatOffset(0, 0x100000000)).toBe("000000000")
  expect([0x1f, 0x20, 0x7e, 0x7f, 0xff].map(byte => printable(byte))).toEqual(["·", " ", "~", "·", "·"])
})

test.each([["0x1f", 31], ["1Fh", 31], ["31", 31], [" 12 ", 12], ["999", 63], ["0xffffffffffffffff", 63], ["", null], ["-1", null], ["1.5", null], ["1e2", null], ["ff", null], ["0x", null], ["1garbage", null]] as const)("parse offset %s", (text, expected) => {
  expect(parseOffset(text, 64)).toBe(expected)
})

test("empty files and out-of-range jumps clamp safely", () => {
  expect(parseOffset("12", 0)).toBe(0)
  expect(clampOffset(-1, 10)).toBe(0)
  expect(clampOffset(99, 10)).toBe(9)
  expect(clampOffset(NaN, 10)).toBe(0)
})

test("inspector respects byte order and signed integer widths", () => {
  const bytes = new Uint8Array([0xfe, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff])
  expect(inspection(bytes)).toMatchObject({ u8: "254", i8: "-2", u16: "65534", i16: "-2", u32: "4294967294", i32: "-2", u64: "18446744073709551614", i64: "-2" })
  expect(inspection(bytes, false)).toMatchObject({ u16: "65279", i16: "-257", u32: "4278190079", i32: "-16777217", i64: "-72057594037927937" })
})

test.each([true, false])("inspector decodes floats with little endian = %s", little => {
  const bytes = new Uint8Array(8)
  const view = new DataView(bytes.buffer)
  view.setFloat32(0, -1.5, little)
  expect(inspection(bytes, little).f32).toBe("-1.5")
  view.setFloat64(0, Math.PI, little)
  expect(inspection(bytes, little).f64).toBe(String(Math.PI))
})

test("short tails never read beyond available bytes", () => {
  expect(inspection(new Uint8Array([65]))).toMatchObject({ u8: "65", i8: "65", u16: MISSING_VALUE, i32: MISSING_VALUE, i64: MISSING_VALUE, f32: MISSING_VALUE, f64: MISSING_VALUE })
  expect(inspect(new Uint8Array(), true).every(item => item.value === MISSING_VALUE)).toBe(true)
  const buffer = new Uint8Array([99, 0x34, 0x12, 99])
  expect(inspection(buffer.subarray(1, 3)).u16).toBe("4660")
})

test.each(["é", "€", "😀", "A", "\uFEFF"])("UTF-8 decodes one code point: %s", text => {
  const bytes = new TextEncoder().encode(`${text}next`)
  expect(inspection(bytes)["UTF-8"]).toBe(`U+${text.codePointAt(0)!.toString(16).toUpperCase().padStart(4, "0")} ${JSON.stringify(text)}`)
})

test.each([[0xc0, 0x80], [0x80], [0xe2, 0x82], [0xed, 0xa0, 0x80], [0xf4, 0x90, 0x80, 0x80], [0xe2, 0x28, 0xa1]].map(bytes => ({ bytes })))("invalid UTF-8 %j", ({ bytes }) => {
  expect(inspection(new Uint8Array(bytes))["UTF-8"]).toBe(INVALID_UTF8)
})

test("copy encodings preserve hex and base64, replacing unprintable text", () => {
  const bytes = new Uint8Array([0, 65, 255])
  expect(encodeSelection(bytes, "hex")).toBe("00 41 FF")
  expect(encodeSelection(bytes, "text")).toBe(".A.")
  expect(encodeSelection(bytes, "base64")).toBe("AEH/")
})

test("chunk math handles exact boundaries and partial last chunks", () => {
  const size = CHUNK_SIZE * 2 + 7
  expect(chunkRange(0, size)).toEqual({ offset: 0, length: CHUNK_SIZE })
  expect(chunkRange(2, size)).toEqual({ offset: CHUNK_SIZE * 2, length: 7 })
  expect(chunkRange(3, size).length).toBe(0)
  expect(chunksFor(CHUNK_SIZE - 1, 2, size)).toEqual([0, 1])
  expect(chunksFor(0, CHUNK_SIZE, size)).toEqual([0])
  expect(chunksFor(CHUNK_SIZE, CHUNK_SIZE, size)).toEqual([1])
  expect(chunksFor(CHUNK_SIZE * 2, 100, size)).toEqual([2])
  expect(chunksFor(0, 10, 0)).toEqual([])
})

test("chunk cache deduplicates in-flight reads and evicts least recently used chunks", async () => {
  const read = mock(async (offset: number, length: number, _signal: AbortSignal) => new Uint8Array(length).fill(offset / CHUNK_SIZE))
  const cache = new ChunkCache({ size: CHUNK_SIZE * 3 + 2, read }, 2)
  const first = cache.load(0)
  expect(cache.load(0)).toBe(first)
  await first
  expect(read).toHaveBeenCalledTimes(1)
  await cache.load(1)
  expect(cache.peek(0)).toBe(0)
  await cache.load(2)
  expect(cache.peek(CHUNK_SIZE)).toBeUndefined()
  expect(cache.peek(0)).toBe(0)
  expect(cache.peek(CHUNK_SIZE * 2)).toBe(2)
  await cache.load(3)
  expect(read.mock.calls.at(-1)).toEqual([CHUNK_SIZE * 3, 2, expect.any(AbortSignal)])
  cache.dispose()
})

test("cache aborts distant reads and ignores a late result from a replaced request", async () => {
  const calls: { signal: AbortSignal; resolve: (bytes: Uint8Array) => void }[] = []
  const source: HexSource = { size: 4, read: (_offset, _length, signal) => new Promise(resolve => calls.push({ signal, resolve })) }
  const cache = new ChunkCache(source)
  const abandoned = cache.load(0).catch(error => error)
  await Promise.resolve()
  cache.retain([])
  expect(calls[0]!.signal.aborted).toBe(true)
  const replacement = cache.load(0)
  await Promise.resolve()
  calls[0]!.resolve(new Uint8Array(4).fill(1))
  expect((await abandoned).name).toBe("AbortError")
  expect(cache.load(0)).toBe(replacement)
  calls[1]!.resolve(new Uint8Array(4).fill(2))
  await replacement
  expect(cache.peek(0)).toBe(2)
  cache.dispose()
  expect(cache.peek(0)).toBeUndefined()
})

test("dispose aborts pending reads and short reads fail", async () => {
  const cache = new ChunkCache(bytesSource(new Uint8Array(4)))
  const pending = cache.load(0)
  cache.dispose()
  await expect(pending).rejects.toMatchObject({ name: "AbortError" })
  const short = new ChunkCache({ size: 4, read: async () => new Uint8Array(2) })
  await expect(short.load(0)).rejects.toThrow(SHORT_READ)
})

test.each([200, 206])("range source accepts HTTP %d", async status => {
  const send = mock(async (_url: unknown, _init?: RequestInit) => new Response(new Uint8Array(status === 200 ? [0, 1, 2, 3, 4] : [2, 3]), { status }))
  const source = rangeSource(FILE_URL, 5, send as unknown as typeof fetch)
  expect(await source.read(2, 2, new AbortController().signal)).toEqual(new Uint8Array([2, 3]))
  expect(send.mock.calls[0]![1]!.headers).toEqual({ Range: "bytes=2-3" })
})

test("range source uses the signed-in fetch by default", async () => {
  const token = localStorage.getItem(DEVICE_TOKEN)
  localStorage.setItem(DEVICE_TOKEN, "hex-test-token")
  const send = spyOn(globalThis, "fetch").mockResolvedValue(new Response(new Uint8Array([65]), { status: 206 }))
  try {
    await rangeSource(FILE_URL, 1).read(0, 1, new AbortController().signal)
    const headers = new Headers(send.mock.calls[0]![1]!.headers)
    expect(headers.get("Authorization")).toBe("Bearer hex-test-token")
    expect(headers.get("Range")).toBe("bytes=0-0")
  } finally {
    send.mockRestore()
    if (token === null) localStorage.removeItem(DEVICE_TOKEN)
    else localStorage.setItem(DEVICE_TOKEN, token)
  }
})

test("range source rejects unexpected statuses and truncated bodies", async () => {
  const signal = new AbortController().signal
  const send = mock(async () => new Response(null, { status: 204 }))
  const source = rangeSource(FILE_URL, 8, send as unknown as typeof fetch)
  await expect(source.read(0, 4, signal)).rejects.toThrow(RANGE_FAILED)
  send.mockImplementation(async () => new Response(new Uint8Array(2), { status: 206 }))
  await expect(source.read(0, 4, signal)).rejects.toThrow(SHORT_READ)
  expect(await source.read(8, 4, signal)).toEqual(new Uint8Array())
})

test("selection reading crosses chunks without padding the result", async () => {
  const bytes = new Uint8Array(CHUNK_SIZE + 2)
  bytes.set([1, 2, 3], CHUNK_SIZE - 1)
  expect(await readSelection(bytesSource(bytes), CHUNK_SIZE - 1, 3, new AbortController().signal)).toEqual(new Uint8Array([1, 2, 3]))
})
