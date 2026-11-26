const DATA_PREFIX = "data:"
const BASE64_MARK = ";base64,"
/** The longest media type and parameters a `data:` URL may carry before its bytes. */
const MAX_HEADER_CHARS = 256
const BASE64 = /[A-Za-z0-9+/]*={0,2}$/y
const ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
const VALUES = new Map([...ALPHABET].map((character, value) => [character, value]))
const PNG = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]
const PNG_HEADER = [0x49, 0x48, 0x44, 0x52]
const GIF = [0x47, 0x49, 0x46, 0x38]
const RIFF = [0x52, 0x49, 0x46, 0x46]
const WEBP = [0x57, 0x45, 0x42, 0x50]
const JPEG_START = 0xd8
const MARKER = 0xff
/** The JPEG markers whose segment declares the frame size: SOF0-3, 5-7, 9-11, 13-15. */
const FRAME_MARKERS = new Set([0xc0, 0xc1, 0xc2, 0xc3, 0xc5, 0xc6, 0xc7, 0xc9, 0xca, 0xcb, 0xcd, 0xce, 0xcf])
/** The JPEG markers that stand alone, without a length: TEM and RST0-7. */
const BARE_MARKERS = new Set([0x01, 0xd0, 0xd1, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7])
/** The most JPEG segments read before the frame's, past which the file counts as unreadable. */
const MAX_SEGMENTS = 256

/** An image's type, as the bytes it starts with tell it, and the size its header declares. */
export interface ImageSize {
  type: "image/png" | "image/jpeg" | "image/gif" | "image/webp"
  width: number
  height: number
}

/** The bytes of a base64 payload, decoded only where asked for. */
class Payload {
  private readonly text: string
  private readonly start: number
  private readonly length: number

  constructor(text: string, start: number) {
    this.text = text
    this.start = start
    const padding = text.endsWith("==") ? 2 : text.endsWith("=") ? 1 : 0
    this.length = Math.floor(((text.length - start) * 3) / 4) - padding
  }

  /** The byte at `offset`, or -1 past the end. */
  byte(offset: number): number {
    if (offset < 0 || offset >= this.length) return -1
    const group = this.start + Math.floor(offset / 3) * 4
    let bits = 0
    for (let index = 0; index < 4; index++) bits = (bits << 6) | (VALUES.get(this.text[group + index]) ?? 0)
    return (bits >> (16 - (offset % 3) * 8)) & 0xff
  }

  matches(offset: number, expected: readonly number[]): boolean {
    return expected.every((value, index) => this.byte(offset + index) === value)
  }

  big16(offset: number): number {
    return (this.byte(offset) << 8) | this.byte(offset + 1)
  }

  big32(offset: number): number {
    return this.big16(offset) * 0x10000 + this.big16(offset + 2)
  }

  little16(offset: number): number {
    return this.byte(offset) | (this.byte(offset + 1) << 8)
  }

  little24(offset: number): number {
    return this.little16(offset) | (this.byte(offset + 2) << 16)
  }
}

/** The size the header of the image a base64 `data:` URL holds declares, read without decoding the
 * rest: null for any URL other than a well-formed base64 PNG, JPEG, GIF, or WebP. SVG counts as
 * unreadable, as its size needs the whole document. */
export function imageSize(url: string): ImageSize | null {
  if (!url.startsWith(DATA_PREFIX)) return null
  const mark = url.indexOf(BASE64_MARK)
  if (mark < 0 || mark > MAX_HEADER_CHARS || url.lastIndexOf(",", mark) >= 0) return null
  const start = mark + BASE64_MARK.length
  BASE64.lastIndex = start
  if ((url.length - start) % 4 !== 0 || !BASE64.test(url)) return null
  const size = headerSize(new Payload(url, start))
  return size && size.width > 0 && size.height > 0 ? size : null
}

function headerSize(bytes: Payload): ImageSize | null {
  if (bytes.matches(0, PNG)) return bytes.matches(12, PNG_HEADER) ? { type: "image/png", width: bytes.big32(16), height: bytes.big32(20) } : null
  if (bytes.matches(0, GIF)) return { type: "image/gif", width: bytes.little16(6), height: bytes.little16(8) }
  if (bytes.matches(0, RIFF) && bytes.matches(8, WEBP)) return webpSize(bytes)
  if (bytes.byte(0) === MARKER && bytes.byte(1) === JPEG_START) return jpegSize(bytes)
  return null
}

function webpSize(bytes: Payload): ImageSize | null {
  const chunk = String.fromCharCode(bytes.byte(12), bytes.byte(13), bytes.byte(14), bytes.byte(15))
  switch (chunk) {
    case "VP8X":
      return { type: "image/webp", width: bytes.little24(24) + 1, height: bytes.little24(27) + 1 }
    case "VP8L": {
      const bits = bytes.byte(21) | (bytes.byte(22) << 8) | (bytes.byte(23) << 16) | (bytes.byte(24) << 24)
      return { type: "image/webp", width: (bits & 0x3fff) + 1, height: ((bits >>> 14) & 0x3fff) + 1 }
    }
    case "VP8 ":
      return { type: "image/webp", width: bytes.little16(26) & 0x3fff, height: bytes.little16(28) & 0x3fff }
    default:
      return null
  }
}

function jpegSize(bytes: Payload): ImageSize | null {
  let offset = 2
  for (let segment = 0; segment < MAX_SEGMENTS; segment++) {
    if (bytes.byte(offset) !== MARKER) return null
    while (bytes.byte(offset) === MARKER) offset++
    const marker = bytes.byte(offset)
    offset++
    if (marker < 0) return null
    if (BARE_MARKERS.has(marker)) continue
    if (FRAME_MARKERS.has(marker)) return { type: "image/jpeg", width: bytes.big16(offset + 5), height: bytes.big16(offset + 3) }
    const length = bytes.big16(offset)
    if (length < 2) return null
    offset += length
  }
  return null
}
