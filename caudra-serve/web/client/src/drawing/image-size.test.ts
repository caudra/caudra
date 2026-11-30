import { expect, test } from "bun:test"

import { base64Length, imageSize, pngStreams, type ImageSize } from "./image-size"

const PNG_SIGNATURE = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]
const GIF_TRAILER = 0x3b

function url(bytes: number[], type = "image/png"): string {
  return `data:${type};base64,${Buffer.from(bytes).toString("base64")}`
}

const big32 = (value: number) => [value >>> 24, (value >>> 16) & 0xff, (value >>> 8) & 0xff, value & 0xff]
const big16 = (value: number) => [value >>> 8, value & 0xff]
const little16 = (value: number) => [value & 0xff, value >>> 8]
const little24 = (value: number) => [value & 0xff, (value >>> 8) & 0xff, value >>> 16]
const little32 = (value: number) => [...little24(value), value >>> 24]
const ascii = (text: string) => [...text].map((character) => character.charCodeAt(0))
const pngChunk = (type: string, body: number[]) => [...big32(body.length), ...ascii(type), ...body, 0, 0, 0, 0]
const pngHeader = (width: number, height: number, colour = 6, depth = 8, interlace = 0) => [...PNG_SIGNATURE, ...pngChunk("IHDR", [...big32(width), ...big32(height), depth, colour, 0, 0, interlace])]
const png = (width: number, height: number, ...chunks: number[][]) => [...pngHeader(width, height), ...chunks.flat(), ...pngChunk("IDAT", [0x78, 0x9c]), ...pngChunk("IEND", [])]
const frameControl = (width: number, height: number, left = 0, top = 0) => pngChunk("fcTL", [...big32(0), ...big32(width), ...big32(height), ...big32(left), ...big32(top), 0, 1, 0, 1, 0, 0])
const gifFrame = (width: number, height: number, left = 0, top = 0) => [0x2c, ...little16(left), ...little16(top), ...little16(width), ...little16(height), 0, 2, 1, 0, 0]
const gif = (width: number, height: number, ...frames: number[][]) => [...ascii("GIF89a"), ...little16(width), ...little16(height), 0, 0, 0, ...frames.flat(), GIF_TRAILER]
const webpChunk = (type: string, body: number[]) => [...ascii(type), ...little32(body.length), ...body, ...(body.length % 2 ? [0] : [])]
const riff = (...chunks: number[][]) => [...ascii("RIFF"), ...little32(4 + chunks.flat().length), ...ascii("WEBP"), ...chunks.flat()]
const lossless = (width: number, height: number) => webpChunk("VP8L", [0x2f, ...little32((width - 1) | ((height - 1) << 14))])
const lossy = (width: number, height: number) => webpChunk("VP8 ", [0, 0, 0, 0x9d, 0x01, 0x2a, ...little16(width), ...little16(height)])
const extended = (width: number, height: number) => webpChunk("VP8X", [0, 0, 0, 0, ...little24(width - 1), ...little24(height - 1)])
const animationFrame = (width: number, height: number, left: number, image: number[]) =>
  webpChunk("ANMF", [...little24(left / 2), ...little24(0), ...little24(width - 1), ...little24(height - 1), 0, 0, 0, 0, ...image])
const jpegSegment = (marker: number, body: number[]) => [0xff, marker, ...big16(body.length + 2), ...body]
const jpegScan = [...jpegSegment(0xda, [1, 1, 0, 0, 63, 0]), 0x12, 0xff, 0x00, 0x34, 0xff, 0xd0, 0x56]
const jpeg = (...segments: number[][]) => [0xff, 0xd8, ...segments.flat(), ...jpegScan, 0xff, 0xd9]
const JPEG_FRAME = jpegSegment(0xc2, [8, ...big16(1080), ...big16(1920), 3])
/** What a still image's structure says beyond its size, which most cases share. */
const STILL = { frames: 1, scans: 0, inflated: 0, interlaced: false }
/** The bytes the rows of a 3 by 2 RGBA PNG inflate to, and of a 1 by 1 frame of one. */
const ROWS_3_BY_2 = 2 * (1 + 3 * 4)
const ROWS_1_BY_1 = 1 + 4

test.each([
  ["a PNG", png(4000, 3000), "image/png", { type: "image/png", width: 4000, height: 3000, ...STILL, inflated: 3000 * (1 + 4000 * 4) }],
  ["a PNG the URL calls another type", png(2, 1), "application/octet-stream", { type: "image/png", width: 2, height: 1, ...STILL, inflated: 1 + 2 * 4 }],
  [
    "an interlaced PNG, whose rows inflate by Adam7 pass",
    [...pngHeader(3, 2, 6, 8, 1), ...pngChunk("IDAT", [1]), ...pngChunk("IEND", [])],
    "image/png",
    { type: "image/png", width: 3, height: 2, ...STILL, inflated: (1 + 4) + (1 + 4) + (1 + 4) + (1 + 3 * 4), interlaced: true }
  ],
  ["an APNG whose frame reaches past its canvas", png(1, 1, frameControl(4000, 3000, 1, 2)), "image/png", { type: "image/png", width: 4001, height: 3002, ...STILL, inflated: ROWS_1_BY_1 }],
  [
    "an APNG whose image is its first frame, whose later frames are read but never decoded",
    [...pngHeader(3, 2), ...frameControl(3, 2), ...pngChunk("IDAT", [1]), ...frameControl(1, 1), ...pngChunk("fdAT", [0, 0, 0, 2, 1]), ...frameControl(1, 1), ...pngChunk("IEND", [])],
    "image/png",
    { type: "image/png", width: 3, height: 2, ...STILL, frames: 3, inflated: ROWS_3_BY_2 }
  ],
  [
    "an APNG whose image is not part of its animation, which draws its first frame",
    [...pngHeader(3, 2), ...pngChunk("IDAT", [1]), ...frameControl(1, 1), ...pngChunk("fdAT", [0, 0, 0, 1, 1]), ...frameControl(1, 1), ...pngChunk("IEND", [])],
    "image/png",
    { type: "image/png", width: 3, height: 2, ...STILL, frames: 2, inflated: ROWS_3_BY_2 + ROWS_1_BY_1 }
  ],
  ["a GIF", gif(640, 480, gifFrame(640, 480)), "image/gif", { type: "image/gif", width: 640, height: 480, ...STILL }],
  ["a GIF whose frames reach past its screen", gif(1, 1, gifFrame(16_000, 10), gifFrame(10, 20, 5, 16_000)), "image/gif", { type: "image/gif", width: 16_000, height: 16_020, ...STILL, frames: 2 }],
  ["a lossy WebP", riff(lossy(320, 200)), "image/webp", { type: "image/webp", width: 320, height: 200, ...STILL }],
  ["a lossless WebP", riff(lossless(64, 200)), "image/webp", { type: "image/webp", width: 64, height: 200, ...STILL }],
  ["an extended WebP", riff(extended(16_384, 10_000), lossless(64, 200)), "image/webp", { type: "image/webp", width: 16_384, height: 10_000, ...STILL }],
  [
    "an animated WebP whose frame reaches past its canvas",
    riff(extended(1, 1), animationFrame(4000, 3000, 10, lossless(4000, 3000))),
    "image/webp",
    { type: "image/webp", width: 4010, height: 3000, ...STILL }
  ],
  [
    "an animated WebP whose frames hold alpha before their bitstreams",
    riff(extended(1, 1), animationFrame(30, 20, 0, [...webpChunk("ALPH", [0, 1, 2]), ...lossy(30, 20)]), animationFrame(30, 20, 0, [...webpChunk("ALPH", [0]), ...lossy(20, 10)])),
    "image/webp",
    { type: "image/webp", width: 30, height: 20, ...STILL, frames: 2 }
  ],
  [
    "an animated WebP whose frame holds another chunk after its bitstream",
    riff(extended(1, 1), animationFrame(30, 20, 0, [...lossy(30, 20), ...webpChunk("UNKN", [1])])),
    "image/webp",
    { type: "image/webp", width: 30, height: 20, ...STILL }
  ],
  [
    "a JPEG whose size follows other segments",
    jpeg(jpegSegment(0xe1, Array(300).fill(0)), jpegSegment(0xdb, Array(64).fill(1)), JPEG_FRAME),
    "image/jpeg",
    { type: "image/jpeg", width: 1920, height: 1080, ...STILL, scans: 1 }
  ],
  ["a progressive JPEG, by its scans", jpeg(JPEG_FRAME, jpegScan, jpegScan), "image/jpeg", { type: "image/jpeg", width: 1920, height: 1080, ...STILL, scans: 3 }]
] as const)("reads the size of %s from its structure", (_, bytes, type, size: Omit<ImageSize, "bytes">) => {
  expect(imageSize(url([...bytes], type))).toEqual({ ...size, bytes: bytes.length })
})

test.each([
  ["an address", "https://example.com/photo.png"],
  ["text", "data:text/plain,hello"],
  ["an SVG", "data:image/svg+xml;base64,PHN2ZyB3aWR0aD0iMTAiLz4="],
  ["bytes of no image", url([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12])],
  ["a PNG cut before its size", url(png(10, 10).slice(0, 20))],
  ["a PNG header alone", url(pngHeader(10, 10))],
  ["a PNG without image data", url([...pngHeader(10, 10), ...pngChunk("IEND", [])])],
  ["a PNG without its end", url(png(10, 10).slice(0, -12))],
  ["a PNG whose chunk runs past its end", url(png(10, 10).slice(0, -1))],
  ["a PNG of no pixels", url(png(0, 10))],
  ["a GIF without frames", url(gif(10, 10))],
  ["a GIF without its trailer", url(gif(10, 10, gifFrame(10, 10)).slice(0, -1))],
  ["a GIF whose frame runs past its end", url(gif(10, 10, gifFrame(10, 10)).slice(0, -3))],
  ["a PNG of a colour type it does not define", url([...pngHeader(3, 2, 5), ...pngChunk("IDAT", [1]), ...pngChunk("IEND", [])])],
  ["a WebP longer than its bytes", url(riff(lossy(320, 200)).slice(0, -1))],
  ["a WebP without an image", url(riff(extended(10, 10)))],
  ["a WebP bitstream too short to declare its size", url(riff(webpChunk("VP8L", [0x2f, 1, 2])))],
  ["a lossy WebP bitstream too short to declare its size", url(riff(webpChunk("VP8 ", [0, 0, 0, 0x9d, 0x01, 0x2a, 10, 0]), lossless(10, 10)))],
  ["an animated WebP frame whose bitstream reaches past the frame", url(riff(extended(40, 40), animationFrame(10, 10, 0, lossless(20, 10))))],
  ["an animated WebP frame without a bitstream", url(riff(extended(10, 10), animationFrame(10, 10, 0, lossless(10, 10)), animationFrame(10, 10, 0, webpChunk("ALPH", [0, 1]))))],
  ["an animated WebP frame whose bitstream it cannot size", url(riff(extended(10, 10), animationFrame(10, 10, 0, lossless(10, 10)), animationFrame(10, 10, 0, webpChunk("VP8 ", [0, 0, 0, 1, 2, 3, 10, 0, 10, 0]))))],
  ["an animated WebP frame whose chunk runs past the frame", url(riff(extended(10, 10), animationFrame(10, 10, 0, [...ascii("VP8L"), ...little32(50), ...lossless(10, 10).slice(8)])))],
  ["an APNG frame control shorter than its fields", url(png(1, 1, pngChunk("fcTL", [...big32(0), ...big32(4000), ...big32(3000)])))],
  ["an APNG frame data chunk shorter than its sequence number", url([...pngHeader(3, 2), ...pngChunk("IDAT", [1]), ...frameControl(1, 1), ...pngChunk("fdAT", [0, 0, 1]), ...pngChunk("IEND", [])])],
  ["an extended WebP header shorter than its canvas", url(riff(webpChunk("VP8X", [0, 0, 0, 0, 1, 0]), lossless(64, 200)))],
  ["a WebP whose chunk's padding byte falls past its end", url(riff(lossless(64, 200)).slice(0, -1).map((byte, index) => (index === 4 ? byte - 1 : byte)))],
  ["an animated WebP frame whose chunk after its bitstream runs past the frame", url(riff(extended(10, 10), animationFrame(10, 10, 0, [...lossless(10, 10), ...ascii("ALPH"), ...little32(50)])))],
  ["an animated WebP frame that ends inside a chunk's head", url(riff(extended(10, 10), animationFrame(10, 10, 0, [...lossless(10, 10), 1, 2])))],
  ["a JPEG frame header shorter than its sides", url(jpeg(jpegSegment(0xc0, [8, ...big16(10)])))],
  ["a JPEG without a frame", url([0xff, 0xd8, ...jpegSegment(0xe0, [1, 2]), 0xff, 0xd9])],
  ["a JPEG without its end", url(jpeg(jpegSegment(0xc0, [8, ...big16(10), ...big16(10), 3])).slice(0, -2))],
  ["a JPEG whose segment runs past its end", url([0xff, 0xd8, 0xff, 0xe0, 0xff, 0xff])],
  ["base64 with stray characters", `data:image/png;base64,${Buffer.from(png(1, 1)).toString("base64").slice(0, -4)}$$$$`],
  ["a media type too long to be one", `data:image/png;${"x".repeat(300)};base64,${Buffer.from(png(1, 1)).toString("base64")}`]
])("reads no size from %s", (_, dataURL) => {
  expect(imageSize(dataURL)).toBeNull()
})

test.each([
  ["a PNG", pngHeader(3, 2), [ROWS_3_BY_2], []],
  ["a PNG of 1 bit a pixel", pngHeader(9, 2, 0, 1), [2 * (1 + 2)], []],
  ["an interlaced PNG, by its Adam7 passes", pngHeader(3, 2, 6, 8, 1), [(1 + 4) + (1 + 4) + (1 + 4) + (1 + 3 * 4)], []],
  ["an APNG whose image is its first frame, without its later frames", [...pngHeader(3, 2), ...frameControl(3, 2)], [ROWS_3_BY_2], [...frameControl(1, 1), ...pngChunk("fdAT", [0, 0, 0, 2, 1])]],
  [
    "an APNG whose image is not part of its animation, with its first frame alone",
    pngHeader(3, 2),
    [ROWS_3_BY_2, ROWS_1_BY_1],
    [...frameControl(1, 1), ...pngChunk("fdAT", [0, 0, 0, 1, 1]), ...frameControl(3, 2), ...pngChunk("fdAT", [0, 0, 0, 3, 1])]
  ]
])("the rows of %s inflate to the bytes its header declares", (_, head, sizes, frames) => {
  const bytes = new Uint8Array([...head, ...pngChunk("IDAT", [1]), ...frames, ...pngChunk("IEND", [])])
  expect(pngStreams(bytes)?.map(({ inflated }) => inflated)).toEqual(sizes)
})

test("an APNG frame's stream holds its frame data chunks alone, past their sequence numbers", () => {
  const bytes = new Uint8Array([...pngHeader(3, 2), ...pngChunk("IDAT", [1]), ...frameControl(1, 1), ...pngChunk("fdAT", [0, 0, 0, 1, 7, 8]), ...pngChunk("fdAT", [0, 0, 0, 2, 9]), ...frameControl(1, 1), ...pngChunk("fdAT", [0, 0, 0, 4, 6]), ...pngChunk("IEND", [])])
  expect(pngStreams(bytes)?.map(({ parts }) => parts.flatMap((part) => [...part]))).toEqual([[1], [7, 8, 9]])
})

test("a PNG of a colour type it does not define has no rows to inflate", () => {
  expect(pngStreams(new Uint8Array([...pngHeader(3, 2, 5), ...pngChunk("IDAT", [1]), ...pngChunk("IEND", [])]))).toBeNull()
})

test.each<[string, string, number | null]>([
  ["no characters", "", 0],
  ["four characters", "AAAA", 3],
  ["one =", "AAA=", 2],
  ["two =", "AA==", 1],
  ["more than two =", "AAAA====", 4],
  ["characters that do not come in fours", "AAAAA", null],
])("decoding base64 of %s allocates the bytes it counts", (_, text, length) => {
  expect(base64Length(text, 0)).toBe(length)
})
