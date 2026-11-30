import type { Size } from "./highlight"

/** The most pixels Visual hands the browser's decoder for one side, as in an image of 8192 × 4096:
 * decoded, it takes 128 MiB. */
export const MAX_IMAGE_PIXELS = 8192 * 4096
const PNG = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]
const GIF = "GIF8"
const RIFF = "RIFF"
const WEBP = "WEBP"
const BMP = "BM"
const ICON_TYPES = [1, 2]
const ICON_ENTRY = 16
const ICON_LARGEST = 256
const JPEG_START = 0xffd8
const MARKER = 0xff
/** The JPEG markers that start a frame and give its size: every SOF but DHT, JPG and DAC. */
const FRAME_MARKERS = new Set([0xc0, 0xc1, 0xc2, 0xc3, 0xc5, 0xc6, 0xc7, 0xc9, 0xca, 0xcb, 0xcd, 0xce, 0xcf])
/** JPEG markers that stand alone, without a length: TEM, RST0 to RST7, and SOI. */
const STANDALONE = new Set([0x01, 0xd0, 0xd1, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8])
const GIF_IMAGE = 0x2c
const GIF_EXTENSION = 0x21
const GIF_TRAILER = 0x3b
const GIF_TABLE = 0x80
const WEBP_SIZE_BITS = 0x3fff
const ISO_CONTAINERS = new Set(["meta", "iprp", "ipco"])
const ISO_FULL_BOXES = new Set(["meta"])
const ISO_LARGE_SIZE = 1
const ISO_TO_END = 0
const SVG_TAG = /<svg\b([^>]*)>/i
const SVG_LENGTH = /^\s*(\d*\.?\d+(?:e[+-]?\d+)?)\s*(px|pt|pc|in|cm|mm)?\s*$/i
/** CSS pixels per unit of each absolute length an SVG may declare its size in. */
const SVG_UNITS: Record<string, number> = { px: 1, pt: 96 / 72, pc: 16, in: 96, cm: 96 / 2.54, mm: 96 / 25.4 }
const VIEW_BOX_FIELDS = 4

/** The size the header of `bytes` declares for a PNG, JPEG, GIF, WebP, BMP, ICO or AVIF image, the
 * largest of its frames and the canvas they sit on where it has several, or null when they are none
 * of those or the header is cut short. */
export function imageSize(bytes: Uint8Array): Size | null {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength)
  try {
    if (PNG.every((byte, index) => bytes[index] === byte)) return sized(view.getUint32(16), view.getUint32(20))
    if (text(bytes, 0, 4) === GIF) return gifSize(view)
    if (text(bytes, 0, 4) === RIFF && text(bytes, 8, 4) === WEBP) return webpSize(bytes, view)
    if (text(bytes, 0, 2) === BMP) return bitmapSize(view, 14)
    if (view.getUint16(0) === JPEG_START) return jpegSize(view)
    if (view.getUint16(0, true) === 0 && ICON_TYPES.includes(view.getUint16(2, true))) return iconSize(bytes, view)
    if (text(bytes, 4, 4) === "ftyp") return isoSize(bytes, view, 0, bytes.length)
  } catch (error) {
    if (!(error instanceof RangeError)) throw error
  }
  return null
}

/** The size an SVG's root element declares in `width` and `height`, either one taken from the
 * shape of its `viewBox` when the other is missing, or the `viewBox` alone; null when it declares
 * neither in absolute units. */
export function svgSize(svg: string): Size | null {
  const attributes = SVG_TAG.exec(svg)?.[1]
  if (attributes === undefined) return null
  const attribute = (name: string) => new RegExp(`(?:^|\\s)${name}\\s*=\\s*(["'])(.*?)\\1`).exec(attributes)?.[2]
  const length = (name: string) => {
    const [, number, unit] = SVG_LENGTH.exec(attribute(name) ?? "") ?? []
    return number === undefined ? null : Number(number) * SVG_UNITS[(unit ?? "px").toLowerCase()]
  }
  const fields = (attribute("viewBox") ?? "").trim().split(/[\s,]+/).map(Number)
  const box = fields.length === VIEW_BOX_FIELDS && fields[2] > 0 && fields[3] > 0 ? { width: fields[2], height: fields[3] } : null
  const [width, height] = [length("width"), length("height")]
  if (width !== null && height !== null) return sized(width, height)
  if (box && width !== null) return sized(width, (width * box.height) / box.width)
  if (box && height !== null) return sized((height * box.width) / box.height, height)
  return box && sized(box.width, box.height)
}

const text = (bytes: Uint8Array, offset: number, length: number) => String.fromCharCode(...bytes.subarray(offset, offset + length))

function sized(width: number, height: number): Size | null {
  const [whole, high] = [Math.ceil(width), Math.ceil(Math.abs(height))]
  return whole > 0 && high > 0 && Number.isFinite(whole) && Number.isFinite(high) ? { width: whole, height: high } : null
}

function grown(size: Size | null, width: number, height: number): Size {
  return { width: Math.max(size?.width ?? 0, width), height: Math.max(size?.height ?? 0, height) }
}

/** The logical screen, grown to hold every frame that reaches past it. */
function gifSize(view: DataView): Size | null {
  let size = sized(view.getUint16(6, true), view.getUint16(8, true))
  let at = 13 + tableLength(view.getUint8(10))
  const skipBlocks = () => {
    for (let length = view.getUint8(at++); length; length = view.getUint8(at++)) at += length
  }
  while (at < view.byteLength) {
    const block = view.getUint8(at++)
    if (block === GIF_TRAILER) break
    if (block === GIF_EXTENSION) {
      at++
      skipBlocks()
    } else if (block === GIF_IMAGE) {
      const [left, top, width, height] = [0, 2, 4, 6].map(offset => view.getUint16(at + offset, true))
      size = grown(size, left + width, top + height)
      at += 9 + tableLength(view.getUint8(at + 8)) + 1
      skipBlocks()
    } else break
  }
  return size
}

const tableLength = (packed: number) => packed & GIF_TABLE ? 3 * 2 ** ((packed & 7) + 1) : 0

function webpSize(bytes: Uint8Array, view: DataView): Size | null {
  switch (text(bytes, 12, 4)) {
    case "VP8 ": return sized(view.getUint16(26, true) & WEBP_SIZE_BITS, view.getUint16(28, true) & WEBP_SIZE_BITS)
    case "VP8L": {
      const bits = view.getUint32(21, true)
      return sized((bits & WEBP_SIZE_BITS) + 1, ((bits >>> 14) & WEBP_SIZE_BITS) + 1)
    }
    case "VP8X": return sized(uint24(view, 24) + 1, uint24(view, 27) + 1)
    default: return null
  }
}

const uint24 = (view: DataView, at: number) => view.getUint16(at, true) | (view.getUint8(at + 2) << 16)

/** A device-independent bitmap's size from its header at `at`: the old core header's 16-bit
 * fields, else the 32-bit ones, whose height is negative for a bitmap stored top down. */
function bitmapSize(view: DataView, at: number): Size | null {
  return view.getUint32(at, true) === 12
    ? sized(view.getUint16(at + 4, true), view.getUint16(at + 6, true))
    : sized(view.getInt32(at + 4, true), view.getInt32(at + 8, true))
}

function jpegSize(view: DataView): Size | null {
  let at = 2
  while (at < view.byteLength) {
    if (view.getUint8(at) !== MARKER) return null
    const marker = view.getUint8(at + 1)
    at += 2
    if (marker === MARKER) {
      at--
      continue
    }
    if (STANDALONE.has(marker)) continue
    if (FRAME_MARKERS.has(marker)) return sized(view.getUint16(at + 5), view.getUint16(at + 3))
    at += view.getUint16(at)
  }
  return null
}

/** The largest image an icon holds, by what each entry says and, for one stored as a PNG or a
 * bitmap, what its own header says. */
function iconSize(bytes: Uint8Array, view: DataView): Size | null {
  let size: Size | null = null
  for (let entry = 0; entry < view.getUint16(4, true); entry++) {
    const at = 6 + entry * ICON_ENTRY
    size = grown(size, view.getUint8(at) || ICON_LARGEST, view.getUint8(at + 1) || ICON_LARGEST)
    const image = view.getUint32(at + 12, true)
    const stored = PNG.every((byte, index) => bytes[image + index] === byte)
      ? sized(view.getUint32(image + 16), view.getUint32(image + 20))
      : bitmapSize(view, image)
    if (stored) size = grown(size, stored.width, stored.height)
  }
  return size
}

/** The largest `ispe` size an ISO media file, such as an AVIF, gives its images, found in the
 * `meta` box between `start` and `end`. */
function isoSize(bytes: Uint8Array, view: DataView, start: number, end: number): Size | null {
  let size: Size | null = null
  for (let at = start; at + 8 <= end;) {
    const declared = view.getUint32(at)
    const type = text(bytes, at + 4, 4)
    const [header, length] = declared === ISO_LARGE_SIZE ? [16, Number(view.getBigUint64(at + 8))] : [8, declared === ISO_TO_END ? end - at : declared]
    if (length < header) return size
    const body = at + header + (ISO_FULL_BOXES.has(type) ? 4 : 0)
    if (type === "ispe") size = grown(size, view.getUint32(body + 4), view.getUint32(body + 8))
    else if (ISO_CONTAINERS.has(type)) {
      const inner = isoSize(bytes, view, body, Math.min(at + length, end))
      if (inner) size = grown(size, inner.width, inner.height)
    }
    at += length
  }
  return size
}
