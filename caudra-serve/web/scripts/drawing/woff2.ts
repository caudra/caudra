import { brotliDecompressSync } from "node:zlib"

const SIGNATURE = 0x774f4632
const HEADER_BYTES = 48
const ARBITRARY_TAG = 63
const KNOWN_TAGS: Record<number, string> = { 0: "cmap", 1: "head", 3: "hmtx", 10: "glyf", 11: "loca" }

export interface FontCoverage {
  unitsPerEm: number
  codepoints: number[]
}

/** The units per em and the codepoints a WOFF2 font maps to a glyph, read from its head and cmap tables. */
export function readCoverage(bytes: Uint8Array): FontCoverage {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength)
  if (view.getUint32(0) !== SIGNATURE) throw new Error("Not a WOFF2 font")
  const tableCount = view.getUint16(12)
  const compressedBytes = view.getUint32(20)
  let offset = HEADER_BYTES
  const base128 = () => {
    let value = 0
    for (let index = 0; index < 5; index++) {
      const byte = view.getUint8(offset++)
      value = value * 128 + (byte & 0x7f)
      if (!(byte & 0x80)) return value
    }
    throw new Error("Malformed UIntBase128 in the WOFF2 table directory")
  }
  const tables = new Map<string, { start: number; length: number }>()
  let position = 0
  for (let index = 0; index < tableCount; index++) {
    const flags = view.getUint8(offset++)
    const known = flags & 0x3f
    const transform = flags >> 6
    let tag = KNOWN_TAGS[known] ?? `#${known}`
    if (known === ARBITRARY_TAG) {
      tag = String.fromCharCode(...bytes.subarray(offset, offset + 4))
      offset += 4
    }
    const original = base128()
    const transformed = tag === "glyf" || tag === "loca" ? transform === 0 : tag === "hmtx" ? transform === 1 : transform !== 0
    const length = transformed ? base128() : original
    tables.set(tag, { start: position, length })
    position += length
  }
  const data = brotliDecompressSync(bytes.subarray(offset, offset + compressedBytes))
  const table = (tag: string) => {
    const found = tables.get(tag)
    if (!found) throw new Error(`The font has no ${tag} table`)
    return new DataView(data.buffer, data.byteOffset + found.start, found.length)
  }
  return { unitsPerEm: table("head").getUint16(18), codepoints: cmapCodepoints(table("cmap")) }
}

function cmapCodepoints(cmap: DataView): number[] {
  let best: { format: number; at: number } | undefined
  for (let index = 0; index < cmap.getUint16(2); index++) {
    const platform = cmap.getUint16(4 + index * 8)
    const encoding = cmap.getUint16(6 + index * 8)
    const at = cmap.getUint32(8 + index * 8)
    const format = cmap.getUint16(at)
    const unicode = platform === 0 || (platform === 3 && (encoding === 1 || encoding === 10))
    if (unicode && (format === 12 || (format === 4 && best?.format !== 12))) best = { format, at }
  }
  if (!best) throw new Error("The font has no Unicode cmap subtable")
  const found = new Set<number>()
  if (best.format === 12) {
    for (let group = 0; group < cmap.getUint32(best.at + 12); group++) {
      const at = best.at + 16 + group * 12
      const first = cmap.getUint32(at)
      const glyph = cmap.getUint32(at + 8)
      for (let codepoint = first; codepoint <= cmap.getUint32(at + 4); codepoint++) {
        if (glyph + codepoint - first !== 0) found.add(codepoint)
      }
    }
  } else {
    const segments = cmap.getUint16(best.at + 6) / 2
    const ends = best.at + 14
    const starts = ends + segments * 2 + 2
    const deltas = starts + segments * 2
    const rangeOffsets = deltas + segments * 2
    for (let segment = 0; segment < segments; segment++) {
      const start = cmap.getUint16(starts + segment * 2)
      const delta = cmap.getInt16(deltas + segment * 2)
      const rangeOffset = cmap.getUint16(rangeOffsets + segment * 2)
      for (let codepoint = start; codepoint <= cmap.getUint16(ends + segment * 2) && codepoint !== 0xffff; codepoint++) {
        let glyph = rangeOffset === 0
          ? (codepoint + delta) & 0xffff
          : cmap.getUint16(rangeOffsets + segment * 2 + rangeOffset + (codepoint - start) * 2)
        if (rangeOffset !== 0 && glyph !== 0) glyph = (glyph + delta) & 0xffff
        if (glyph !== 0) found.add(codepoint)
      }
    }
  }
  return [...found].sort((a, b) => a - b)
}
