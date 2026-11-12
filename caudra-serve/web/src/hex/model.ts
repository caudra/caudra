export const INVALID_OFFSET = "Enter a decimal offset or hex such as 0x1f or 1Fh."
export const MISSING_VALUE = "—"
export const INVALID_UTF8 = "invalid"
export const COPY_LIMIT = 1024 * 1024
export const COPY_TOO_LARGE = "Select at most 1 MiB to copy."
export const CHUNK_SIZE = 64 * 1024

export type CopyFormat = "hex" | "text" | "base64"
export type Inspection = { type: string; value: string }[]

export function clampOffset(offset: number, size: number) {
  return Math.max(0, Math.min(Math.max(0, size - 1), Math.trunc(offset) || 0))
}

export function parseOffset(input: string, size: number): number | null {
  const text = input.trim()
  const hex = /^0x[\da-f]+$/i.test(text) ? text : /^[\da-f]+h$/i.test(text) ? `0x${text.slice(0, -1)}` : null
  if (!hex && !/^\d+$/.test(text)) return null
  const value = BigInt(hex ?? text)
  return Number(value > BigInt(Math.max(0, size - 1)) ? BigInt(Math.max(0, size - 1)) : value)
}

export function formatOffset(offset: number, size: number) {
  return offset.toString(16).toUpperCase().padStart(Math.max(8, size.toString(16).length), "0")
}

export function formatByte(byte: number) {
  return byte.toString(16).toUpperCase().padStart(2, "0")
}

export function printable(byte: number, replacement = "·") {
  return byte >= 0x20 && byte <= 0x7e ? String.fromCharCode(byte) : replacement
}

export function formatRow(bytes: Uint8Array, offset: number, size: number) {
  return { offset: formatOffset(offset, size), hex: Array.from(bytes, formatByte).join(" "), ascii: Array.from(bytes, byte => printable(byte)).join("") }
}

export function chunkRange(index: number, size: number) {
  const offset = index * CHUNK_SIZE
  return { offset, length: Math.max(0, Math.min(CHUNK_SIZE, size - offset)) }
}

export function chunksFor(offset: number, length: number, size: number) {
  const end = Math.min(size, offset + length)
  if (length <= 0 || offset >= end) return []
  const first = Math.floor(offset / CHUNK_SIZE)
  const last = Math.floor((end - 1) / CHUNK_SIZE)
  return Array.from({ length: last - first + 1 }, (_, index) => first + index)
}

export function encodeSelection(bytes: Uint8Array, format: CopyFormat) {
  if (format === "hex") return Array.from(bytes, formatByte).join(" ")
  if (format === "text") return Array.from(bytes, byte => printable(byte, ".")).join("")
  return btoa(Array.from(bytes, byte => String.fromCharCode(byte)).join(""))
}

function utf8(bytes: Uint8Array) {
  if (!bytes.length) return MISSING_VALUE
  const first = bytes[0]!
  const length = first < 0x80 ? 1 : first >= 0xc2 && first <= 0xdf ? 2 : first >= 0xe0 && first <= 0xef ? 3 : first >= 0xf0 && first <= 0xf4 ? 4 : 0
  if (!length || bytes.length < length) return INVALID_UTF8
  try {
    const text = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes.subarray(0, length))
    return `U+${text.codePointAt(0)!.toString(16).toUpperCase().padStart(4, "0")} ${JSON.stringify(text)}`
  } catch {
    return INVALID_UTF8
  }
}

export function inspect(bytes: Uint8Array, littleEndian: boolean): Inspection {
  const data = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength)
  const value = (length: number, read: () => number | bigint) => bytes.length >= length ? String(read()) : MISSING_VALUE
  return [
    { type: "u8", value: value(1, () => data.getUint8(0)) },
    { type: "i8", value: value(1, () => data.getInt8(0)) },
    { type: "u16", value: value(2, () => data.getUint16(0, littleEndian)) },
    { type: "i16", value: value(2, () => data.getInt16(0, littleEndian)) },
    { type: "u32", value: value(4, () => data.getUint32(0, littleEndian)) },
    { type: "i32", value: value(4, () => data.getInt32(0, littleEndian)) },
    { type: "u64", value: value(8, () => data.getBigUint64(0, littleEndian)) },
    { type: "i64", value: value(8, () => data.getBigInt64(0, littleEndian)) },
    { type: "f32", value: value(4, () => data.getFloat32(0, littleEndian)) },
    { type: "f64", value: value(8, () => data.getFloat64(0, littleEndian)) },
    { type: "UTF-8", value: utf8(bytes) }
  ]
}
