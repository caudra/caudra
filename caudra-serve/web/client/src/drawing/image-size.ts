const DATA_PREFIX = "data:"
const BASE64_MARK = ";base64,"
/** The longest media type and parameters a `data:` URL may carry before its bytes. */
const MAX_HEADER_CHARS = 256
const ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
const PADDING = "=".charCodeAt(0)
const MAX_PADDING = 2
const BASE64_QUANTUM = 4
const BYTES_PER_QUANTUM = 3
const NOT_BASE64 = -1
const SEXTETS = (() => {
  const values = new Int8Array(128).fill(NOT_BASE64)
  for (let index = 0; index < ALPHABET.length; index++) values[ALPHABET.charCodeAt(index)] = index
  return values
})()
const PNG = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]
const GIF = [0x47, 0x49, 0x46, 0x38]
const RIFF = [0x52, 0x49, 0x46, 0x46]
const WEBP = [0x57, 0x45, 0x42, 0x50]
const JPEG_START = 0xd8
const JPEG_END = 0xd9
const JPEG_SCAN = 0xda
const MARKER = 0xff
const STUFFED = 0x00
/** The JPEG markers whose segment declares the frame size: SOF0-3, 5-7, 9-11, 13-15. */
const FRAME_MARKERS: ReadonlySet<number> = new Set([0xc0, 0xc1, 0xc2, 0xc3, 0xc5, 0xc6, 0xc7, 0xc9, 0xca, 0xcb, 0xcd, 0xce, 0xcf])
/** The JPEG markers that stand alone, without a length: TEM and RST0-7. */
const BARE_MARKERS: ReadonlySet<number> = new Set([0x01, 0xd0, 0xd1, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7])
/** PNG chunk framing: a length and a type before the data, a CRC after it. */
const PNG_CHUNK_HEAD = 8
const PNG_CHUNK_FRAMING = 12
const PNG_HEADER_LENGTH = 13
/** Where the header's data starts: its width, height, bit depth, colour type, and interlace method. */
const PNG_HEADER_DATA = 16
/** The sequence number before an APNG frame's data. */
const APNG_SEQUENCE = 4
/** The fewest bytes a PNG chunk of each type the size reads holds: an APNG frame control's sequence
 * number, size, offset, delay, and disposal, and a frame data chunk's sequence number. */
const PNG_RECORDS: ReadonlyMap<string, number> = new Map([
  ["fcTL", 26],
  ["fdAT", APNG_SEQUENCE],
])
/** The channels a pixel of each PNG colour type holds, and the bit depths it may have. */
const PNG_CHANNELS: ReadonlyMap<number, { count: number; depths: ReadonlySet<number> }> = new Map([
  [0, { count: 1, depths: new Set([1, 2, 4, 8, 16]) }],
  [2, { count: 3, depths: new Set([8, 16]) }],
  [3, { count: 1, depths: new Set([1, 2, 4, 8]) }],
  [4, { count: 2, depths: new Set([8, 16]) }],
  [6, { count: 4, depths: new Set([8, 16]) }],
])
/** The seven Adam7 passes: the column and row each starts at, and how far apart their pixels are. */
const ADAM7 = [
  [0, 0, 8, 8],
  [4, 0, 8, 8],
  [0, 4, 4, 8],
  [2, 0, 4, 4],
  [0, 2, 2, 4],
  [1, 0, 2, 2],
  [0, 1, 1, 2],
]
const GIF_SCREEN = 6
const GIF_HEADER_END = 13
const GIF_IMAGE = 0x2c
const GIF_EXTENSION = 0x21
const GIF_TRAILER = 0x3b
const GIF_IMAGE_HEAD = 10
const COLOR_TABLE = 0x80
const COLOR_TABLE_SIZE = 0x07
const RIFF_HEAD = 8
const WEBP_FIRST_CHUNK = 12
const WEBP_LOSSY_START = [0x9d, 0x01, 0x2a]
const WEBP_LOSSLESS_SIGNATURE = 0x2f
/** The bytes a VP8 bitstream declares its size in: a frame tag, a start code, and two sides. */
const WEBP_LOSSY_HEAD = 10
/** The bytes a VP8L bitstream declares its size in: a signature and the packed sides. */
const WEBP_LOSSLESS_HEAD = 5
const WEBP_SIDE = 0x3fff
/** An animated WebP frame's offset counts in twos. */
const WEBP_OFFSET_UNIT = 2
/** The bytes of an animated WebP frame's position, size, timing, and flags before its bitstream. */
const WEBP_FRAME_HEAD = 16
/** The fewest bytes a WebP chunk of each type the size reads holds: the extended header's flags and
 * canvas, and the bytes each bitstream declares its size in. */
const WEBP_RECORDS: ReadonlyMap<string, number> = new Map([
  ["VP8X", 10],
  ["VP8 ", WEBP_LOSSY_HEAD],
  ["VP8L", WEBP_LOSSLESS_HEAD],
])
/** The bytes of a JPEG frame header up to its component count: its length, precision, and sides. */
const JPEG_FRAME_HEAD = 8

/** The image types a picture draws. */
export const IMAGE_TYPES = ["image/png", "image/jpeg", "image/gif", "image/webp"] as const
export type ImageType = (typeof IMAGE_TYPES)[number]

/** An image's type, as the bytes it starts with tell it, the most pixels across and down it
 * decodes to: its canvas, or more where one of its frames reaches past it, and what else its
 * structure says its decode costs. */
export interface ImageSize {
  type: ImageType
  width: number
  height: number
  /** The bytes of the file. */
  bytes: number
  /** The frames of an animation, or 1. */
  frames: number
  /** The scans of a JPEG, or 0. */
  scans: number
  /** The bytes the PNG streams a picture checks inflate to, or 0. */
  inflated: number
  /** Whether a PNG stores its rows in Adam7 passes. */
  interlaced: boolean
}

type Structure = Omit<ImageSize, "bytes">

/** A zlib stream of a PNG, split as its chunks hold it, and the bytes it must inflate to. */
export interface PngStream {
  parts: Uint8Array<ArrayBuffer>[]
  inflated: number
}

interface Chunk {
  type: string
  body: number
  length: number
}

/** The bytes of a base64 `data:` URL whose media type and parameters fit `MAX_HEADER_CHARS`, or
 * null for any other URL. */
export function dataBytes(url: string): Uint8Array<ArrayBuffer> | null {
  if (!url.startsWith(DATA_PREFIX)) return null
  const mark = url.indexOf(BASE64_MARK)
  if (mark < 0 || mark > MAX_HEADER_CHARS || url.lastIndexOf(",", mark) >= 0) return null
  return base64Bytes(url, mark + BASE64_MARK.length)
}

/** The size of the image a base64 `data:` URL holds, read from its structure without decoding its
 * pixels: null unless it is a whole PNG, JPEG, GIF, or WebP file, each walked to its end in time that
 * grows with its bytes. SVG counts as unreadable, as its size needs the whole document. */
export function imageSize(url: string): ImageSize | null {
  const bytes = dataBytes(url)
  return bytes && fileSize(bytes)
}

/** The size of the image file `bytes`, as `imageSize` reads it. */
export function fileSize(bytes: Uint8Array<ArrayBuffer>): ImageSize | null {
  const size = structureSize(bytes)
  return size && size.width > 0 && size.height > 0 ? { ...size, bytes: bytes.length } : null
}

function structureSize(bytes: Uint8Array<ArrayBuffer>): Structure | null {
  if (matches(bytes, 0, PNG)) return pngSize(bytes)
  if (matches(bytes, 0, GIF)) return gifSize(bytes)
  if (matches(bytes, 0, RIFF) && matches(bytes, RIFF_HEAD, WEBP)) return webpSize(bytes)
  if (bytes[0] === MARKER && bytes[1] === JPEG_START) return jpegSize(bytes)
  return null
}

/** A PNG's size: its header's, grown to reach any APNG frame, once its chunks run whole from the
 * header to the end with image data between, in a pixel format PNG defines. */
function pngSize(bytes: Uint8Array<ArrayBuffer>): Structure | null {
  const chunks = pngChunks(bytes)
  const streams = chunks && drawnStreams(bytes, chunks)
  if (!streams || streams[0].parts.length === 0) return null
  let width = big32(bytes, PNG_HEADER_DATA)
  let height = big32(bytes, PNG_HEADER_DATA + 4)
  let frames = 0
  for (const { type, body } of chunks) {
    if (type !== "fcTL") continue
    width = Math.max(width, big32(bytes, body + 12) + big32(bytes, body + 4))
    height = Math.max(height, big32(bytes, body + 16) + big32(bytes, body + 8))
    frames++
  }
  const inflated = streams.reduce((sum, stream) => sum + stream.inflated, 0)
  return { type: "image/png", width, height, frames: Math.max(1, frames), scans: 0, inflated, interlaced: interlaced(bytes) }
}

/** The chunks of a PNG that run whole from its header to its end, each as long as its type's record,
 * or null. */
function pngChunks(bytes: Uint8Array): Chunk[] | null {
  if (!matches(bytes, 0, PNG) || big32(bytes, PNG.length) !== PNG_HEADER_LENGTH || chunkType(bytes, PNG.length) !== "IHDR") return null
  const chunks: Chunk[] = []
  for (let offset = PNG.length; offset + PNG_CHUNK_FRAMING <= bytes.length; ) {
    const length = big32(bytes, offset)
    const next = offset + PNG_CHUNK_FRAMING + length
    if (next > bytes.length) return null
    const type = chunkType(bytes, offset)
    if (length < (PNG_RECORDS.get(type) ?? 0)) return null
    chunks.push({ type, body: offset + PNG_CHUNK_HEAD, length })
    if (type === "IEND") return chunks
    offset = next
  }
  return null
}

/** The zlib streams of a whole PNG that a browser may draw, each with the bytes its rows inflate
 * to; or null for a pixel format PNG does not define. */
export function pngStreams(bytes: Uint8Array<ArrayBuffer>): PngStream[] | null {
  const chunks = pngChunks(bytes)
  return chunks && drawnStreams(bytes, chunks)
}

/** The streams of `chunks` a browser may draw: browsers draw an animation's first frame alone, which
 * is the image's own data when a frame control comes before it, and else the first frame after it,
 * so both count then. */
function drawnStreams(bytes: Uint8Array<ArrayBuffer>, chunks: readonly Chunk[]): PngStream[] | null {
  const channels = PNG_CHANNELS.get(bytes[PNG_HEADER_DATA + 9])
  const depth = bytes[PNG_HEADER_DATA + 8]
  if (channels === undefined || !channels.depths.has(depth)) return null
  const pixelBits = channels.count * depth
  const image: PngStream = { parts: [], inflated: inflatedSize(big32(bytes, PNG_HEADER_DATA), big32(bytes, PNG_HEADER_DATA + 4), pixelBits, interlaced(bytes)) }
  const streams = [image]
  let firstFrame = true
  let frame: PngStream | null = null
  for (const { type, body, length } of chunks) {
    if (type === "IDAT") image.parts.push(bytes.subarray(body, body + length))
    else if (type === "fcTL") {
      frame = firstFrame && image.parts.length > 0 ? { parts: [], inflated: inflatedSize(big32(bytes, body + 4), big32(bytes, body + 8), pixelBits, interlaced(bytes)) } : null
      if (frame !== null) streams.push(frame)
      firstFrame = false
    } else if (type === "fdAT" && frame !== null && length > APNG_SEQUENCE) frame.parts.push(bytes.subarray(body + APNG_SEQUENCE, body + length))
  }
  return streams
}

function interlaced(bytes: Uint8Array): boolean {
  return bytes[PNG_HEADER_DATA + 12] === 1
}

/** The bytes the rows of a `width` by `height` image of `pixelBits` bits a pixel inflate to: a filter
 * byte and the packed pixels each, in each Adam7 pass when interlaced. */
function inflatedSize(width: number, height: number, pixelBits: number, interlaced: boolean): number {
  const rows = (passWidth: number, passHeight: number) => (passWidth === 0 || passHeight === 0 ? 0 : passHeight * (1 + Math.ceil((passWidth * pixelBits) / 8)))
  if (!interlaced) return rows(width, height)
  let size = 0
  for (const [left, top, across, down] of ADAM7)
    size += rows(Math.max(0, Math.ceil((width - left) / across)), Math.max(0, Math.ceil((height - top) / down)))
  return size
}

/** A GIF's size: its logical screen, grown to reach every frame, once its blocks run whole to the
 * trailer with at least one frame. */
function gifSize(bytes: Uint8Array): Structure | null {
  let width = little16(bytes, GIF_SCREEN)
  let height = little16(bytes, GIF_SCREEN + 2)
  let offset = GIF_HEADER_END + colorTable(bytes[GIF_HEADER_END - 3])
  let frames = 0
  while (offset < bytes.length) {
    const block = bytes[offset]
    if (block === GIF_TRAILER) return frames > 0 ? { type: "image/gif", width, height, frames, scans: 0, inflated: 0, interlaced: false } : null
    if (block === GIF_IMAGE) {
      if (offset + GIF_IMAGE_HEAD > bytes.length) return null
      width = Math.max(width, little16(bytes, offset + 1) + little16(bytes, offset + 5))
      height = Math.max(height, little16(bytes, offset + 3) + little16(bytes, offset + 7))
      offset = subBlocks(bytes, offset + GIF_IMAGE_HEAD + colorTable(bytes[offset + 9]) + 1)
      frames++
    } else if (block === GIF_EXTENSION) offset = subBlocks(bytes, offset + 2)
    else return null
  }
  return null
}

/** The bytes a GIF colour table that a block's `flags` declare takes. */
function colorTable(flags: number): number {
  return flags & COLOR_TABLE ? 3 << ((flags & COLOR_TABLE_SIZE) + 1) : 0
}

/** Where the data sub-blocks that start at `offset` end, or past the end of `bytes` when they do not. */
function subBlocks(bytes: Uint8Array, offset: number): number {
  while (offset < bytes.length) {
    const length = bytes[offset]
    offset += 1 + length
    if (length === 0) return offset
  }
  return bytes.length + 1
}

/** A WebP's size: its canvas or bitstream, grown to reach every animation frame, once its chunks
 * run whole to the end its RIFF header declares and each frame's chunks run whole within it, with a
 * bitstream that declares a size within the frame. */
function webpSize(bytes: Uint8Array): Structure | null {
  const end = RIFF_HEAD + little32(bytes, 4)
  const chunks = end <= bytes.length ? riffChunks(bytes, WEBP_FIRST_CHUNK, end) : null
  if (chunks === null) return null
  let width = 0
  let height = 0
  let images = 0
  const grow = (size: { width: number; height: number } | null) => {
    if (size === null) return false
    width = Math.max(width, size.width)
    height = Math.max(height, size.height)
    return true
  }
  for (const { type, body, length } of chunks) {
    if (type === "VP8X") grow({ width: little24(bytes, body + 4) + 1, height: little24(bytes, body + 7) + 1 })
    else if (type === "VP8 " || type === "VP8L") {
      if (!grow(bitstreamSize(bytes, type, body))) return null
      images++
    } else if (type === "ANMF") {
      const frame = { width: little24(bytes, body + 6) + 1, height: little24(bytes, body + 9) + 1 }
      const image = frameBitstream(bytes, body + WEBP_FRAME_HEAD, body + length)
      if (image === null || image.width > frame.width || image.height > frame.height) return null
      grow({ width: little24(bytes, body) * WEBP_OFFSET_UNIT + frame.width, height: little24(bytes, body + 3) * WEBP_OFFSET_UNIT + frame.height })
      images++
    }
  }
  return images > 0 ? { type: "image/webp", width, height, frames: images, scans: 0, inflated: 0, interlaced: false } : null
}

/** The size of the first bitstream an animation frame holds in its chunks from `offset` to `end`,
 * past any alpha or other chunk before it, or null unless they all run whole within the frame and
 * the first bitstream declares one. */
function frameBitstream(bytes: Uint8Array, offset: number, end: number): { width: number; height: number } | null {
  const bitstream = riffChunks(bytes, offset, end)?.find(({ type }) => type === "VP8 " || type === "VP8L")
  return bitstream ? bitstreamSize(bytes, bitstream.type, bitstream.body) : null
}

/** The RIFF chunks from `offset` to `end`, or null unless each runs whole within them, its padding
 * byte included, and is as long as its type's record. */
function riffChunks(bytes: Uint8Array, offset: number, end: number): Chunk[] | null {
  const chunks: Chunk[] = []
  while (offset < end) {
    const length = little32(bytes, offset + 4)
    const body = offset + RIFF_HEAD
    const type = ascii4(bytes, offset)
    offset = body + length + (length & 1)
    if (offset > end || length < (WEBP_RECORDS.get(type) ?? 0)) return null
    chunks.push({ type, body, length })
  }
  return chunks
}

/** The size the VP8 or VP8L bitstream of a chunk of `type` whose data starts at `offset` declares, or
 * null when it does not start as one. */
function bitstreamSize(bytes: Uint8Array, type: string, offset: number): { width: number; height: number } | null {
  if (type === "VP8 ") return matches(bytes, offset + 3, WEBP_LOSSY_START) ? { width: little16(bytes, offset + 6) & WEBP_SIDE, height: little16(bytes, offset + 8) & WEBP_SIDE } : null
  if (type !== "VP8L" || bytes[offset] !== WEBP_LOSSLESS_SIGNATURE) return null
  const bits = little32(bytes, offset + 1)
  return { width: (bits & WEBP_SIDE) + 1, height: ((bits >>> 14) & WEBP_SIDE) + 1 }
}

/** A JPEG's size: the largest its frame headers declare, once its segments and scans run whole to
 * the end marker. */
function jpegSize(bytes: Uint8Array): Structure | null {
  let width = 0
  let height = 0
  let scans = 0
  let offset = 2
  while (offset < bytes.length) {
    if (bytes[offset] !== MARKER) return null
    while (bytes[offset] === MARKER) offset++
    if (offset >= bytes.length) return null
    const marker = bytes[offset++]
    if (marker === JPEG_END) return width > 0 ? { type: "image/jpeg", width, height, frames: 1, scans, inflated: 0, interlaced: false } : null
    if (BARE_MARKERS.has(marker)) continue
    const length = big16(bytes, offset)
    if (length < 2 || offset + length > bytes.length) return null
    if (FRAME_MARKERS.has(marker)) {
      if (length < JPEG_FRAME_HEAD) return null
      height = Math.max(height, big16(bytes, offset + 3))
      width = Math.max(width, big16(bytes, offset + 5))
    }
    offset += length
    if (marker === JPEG_SCAN) {
      offset = scanEnd(bytes, offset)
      scans++
    }
  }
  return null
}

/** Where the entropy-coded data of a JPEG scan that starts at `offset` ends: at the next marker that
 * is neither a stuffed byte nor a restart. */
function scanEnd(bytes: Uint8Array, offset: number): number {
  while (offset + 1 < bytes.length) {
    if (bytes[offset] === MARKER) {
      const next = bytes[offset + 1]
      if (next !== STUFFED && !(next >= 0xd0 && next <= 0xd7) && next !== MARKER) return offset
    }
    offset++
  }
  return bytes.length
}

/** How many bytes decoding the base64 text of `text` from `start` allocates before it checks a
 * character: three for each four, less one for each of the last two that is `=`; or null when the
 * characters do not come in fours, which it refuses before it allocates. */
export function base64Length(text: string, start: number): number | null {
  const characters = text.length - start
  if (characters < 0 || characters % BASE64_QUANTUM !== 0) return null
  let padding = 0
  while (padding < MAX_PADDING && padding < characters && text.charCodeAt(text.length - 1 - padding) === PADDING) padding++
  return (characters / BASE64_QUANTUM) * BYTES_PER_QUANTUM - padding
}

/** The bytes the base64 text of `text` from `start` holds, or null unless it is whole base64. */
function base64Bytes(text: string, start: number): Uint8Array<ArrayBuffer> | null {
  const length = base64Length(text, start)
  if (length === null) return null
  const padding = ((text.length - start) / BASE64_QUANTUM) * BYTES_PER_QUANTUM - length
  const bytes = new Uint8Array(length)
  let written = 0
  for (let index = start; index < text.length; index += 4) {
    let group = 0
    for (let place = 0; place < 4; place++) {
      const code = text.charCodeAt(index + place)
      const last = index + 4 === text.length
      if (code === PADDING && last && place >= 4 - padding) {
        group <<= 6
        continue
      }
      const value = code < SEXTETS.length ? SEXTETS[code] : NOT_BASE64
      if (value === NOT_BASE64) return null
      group = (group << 6) | value
    }
    for (let shift = 16; shift >= 0 && written < bytes.length; shift -= 8) bytes[written++] = (group >> shift) & 0xff
  }
  return bytes
}

function matches(bytes: Uint8Array, offset: number, expected: readonly number[]): boolean {
  return expected.every((value, index) => bytes[offset + index] === value)
}

/** The type of the PNG chunk at `offset`, which follows its length. */
function chunkType(bytes: Uint8Array, offset: number): string {
  return ascii4(bytes, offset + 4)
}

function ascii4(bytes: Uint8Array, offset: number): string {
  return String.fromCharCode(bytes[offset] ?? 0, bytes[offset + 1] ?? 0, bytes[offset + 2] ?? 0, bytes[offset + 3] ?? 0)
}

function big16(bytes: Uint8Array, offset: number): number {
  return ((bytes[offset] ?? 0) << 8) | (bytes[offset + 1] ?? 0)
}

function big32(bytes: Uint8Array, offset: number): number {
  return big16(bytes, offset) * 0x10000 + big16(bytes, offset + 2)
}

function little16(bytes: Uint8Array, offset: number): number {
  return (bytes[offset] ?? 0) | ((bytes[offset + 1] ?? 0) << 8)
}

function little24(bytes: Uint8Array, offset: number): number {
  return little16(bytes, offset) | ((bytes[offset + 2] ?? 0) << 16)
}

function little32(bytes: Uint8Array, offset: number): number {
  return little16(bytes, offset) + little16(bytes, offset + 2) * 0x10000
}
