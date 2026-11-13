import { SIDES, type BinarySource } from "./source"

/** The encodings binary content can be read as text in. */
export const ENCODINGS = ["utf-8", "utf-16le", "utf-16be", "windows-1252", "iso-8859-1"] as const
export type Encoding = typeof ENCODINGS[number]
export const ENCODING_LABELS: Record<Encoding, string> = {
  "utf-8": "UTF-8", "utf-16le": "UTF-16LE", "utf-16be": "UTF-16BE", "windows-1252": "Windows-1252", "iso-8859-1": "ISO-8859-1",
}
/** The most bytes the server sends of a file, and so the most read as text. */
export const MAX_TEXT_BYTES = 8 * 1024 * 1024
const BOMS: readonly (readonly [Encoding, readonly number[]])[] = [["utf-8", [0xef, 0xbb, 0xbf]], ["utf-16le", [0xff, 0xfe]], ["utf-16be", [0xfe, 0xff]]]
/** Bytes per `String.fromCharCode` call, under every engine's argument limit. */
const LATIN1_CHUNK = 0x8000

/** Whether every side there can be read whole: its size is known and the server sends it all. */
export function readableAsText(source: BinarySource): boolean {
  return !!source.read && SIDES.every(side => {
    const info = source.side(side)
    return !info || (info.size !== null && info.size <= MAX_TEXT_BYTES)
  })
}

/** The encoding the bytes' byte order mark names, if they start with one. */
export function bomEncoding(bytes: Uint8Array): Encoding | null {
  return BOMS.find(([, mark]) => mark.every((byte, index) => bytes[index] === byte))?.[0] ?? null
}

function validUtf8(bytes: Uint8Array): boolean {
  try { new TextDecoder("utf-8", { fatal: true }).decode(bytes); return true } catch { return false }
}

/** What the bytes most likely are: what their byte order mark says, else UTF-8 when they decode
 * as it, else Windows-1252, which decodes any byte. */
export function defaultEncoding(bytes: Uint8Array): Encoding {
  return bomEncoding(bytes) ?? (validUtf8(bytes) ? "utf-8" : "windows-1252")
}

/** The bytes as text in `encoding`, a replacement character for each sequence it cannot read.
 * ISO-8859-1 maps each byte to its code point: browsers read that label as Windows-1252. */
export function decode(bytes: Uint8Array, encoding: Encoding): string {
  if (encoding !== "iso-8859-1") return new TextDecoder(encoding).decode(bytes)
  const parts: string[] = []
  for (let offset = 0; offset < bytes.length; offset += LATIN1_CHUNK) parts.push(String.fromCharCode(...bytes.subarray(offset, offset + LATIN1_CHUNK)))
  return parts.join("")
}
