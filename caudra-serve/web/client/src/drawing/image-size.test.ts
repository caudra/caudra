import { expect, test } from "bun:test"

import { imageSize, pngStreams, type ImageSize } from "./image-size"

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
const jpeg = (...segments: number[][]) => [0xff, 0xd8, ...segments.flat(), ...jpegSegment(0xda, [1, 1, 0, 0, 63, 0]), 0x12, 0xff, 0x00, 0x34, 0xff, 0xd0, 0x56, 0xff, 0xd9]

test.each([
  ["a PNG", url(png(4000, 3000)), { type: "image/png", width: 4000, height: 3000 }],
  ["a PNG the URL calls another type", url(png(2, 1), "application/octet-stream"), { type: "image/png", width: 2, height: 1 }],
  ["an APNG whose frame reaches past its canvas", url(png(1, 1, frameControl(4000, 3000, 1, 2))), { type: "image/png", width: 4001, height: 3002 }],
  ["a GIF", url(gif(640, 480, gifFrame(640, 480))), { type: "image/gif", width: 640, height: 480 }],
  ["a GIF whose frames reach past its screen", url(gif(1, 1, gifFrame(16_000, 10), gifFrame(10, 20, 5, 16_000))), { type: "image/gif", width: 16_000, height: 16_020 }],
  ["a lossy WebP", url(riff(lossy(320, 200))), { type: "image/webp", width: 320, height: 200 }],
  ["a lossless WebP", url(riff(lossless(64, 200))), { type: "image/webp", width: 64, height: 200 }],
  ["an extended WebP", url(riff(extended(16_384, 10_000), lossless(64, 200))), { type: "image/webp", width: 16_384, height: 10_000 }],
  ["an animated WebP whose frame reaches past its canvas", url(riff(extended(1, 1), animationFrame(4000, 3000, 10, lossless(4000, 3000)))), { type: "image/webp", width: 4010, height: 3000 }],
  [
    "a JPEG whose size follows other segments",
    url(jpeg(jpegSegment(0xe1, Array(300).fill(0)), jpegSegment(0xdb, Array(64).fill(1)), jpegSegment(0xc2, [8, ...big16(1080), ...big16(1920), 3]))),
    { type: "image/jpeg", width: 1920, height: 1080 }
  ]
] as const)("reads the size of %s from its structure", (_, dataURL, size: ImageSize) => {
  expect(imageSize(dataURL)).toEqual(size)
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
  ["a WebP longer than its bytes", url(riff(lossy(320, 200)).slice(0, -1))],
  ["a WebP without an image", url(riff(extended(10, 10)))],
  ["a JPEG without a frame", url([0xff, 0xd8, ...jpegSegment(0xe0, [1, 2]), 0xff, 0xd9])],
  ["a JPEG without its end", url(jpeg(jpegSegment(0xc0, [8, ...big16(10), ...big16(10), 3])).slice(0, -2))],
  ["a JPEG whose segment runs past its end", url([0xff, 0xd8, 0xff, 0xe0, 0xff, 0xff])],
  ["base64 with stray characters", `data:image/png;base64,${Buffer.from(png(1, 1)).toString("base64").slice(0, -4)}$$$$`],
  ["a media type too long to be one", `data:image/png;${"x".repeat(300)};base64,${Buffer.from(png(1, 1)).toString("base64")}`]
])("reads no size from %s", (_, dataURL) => {
  expect(imageSize(dataURL)).toBeNull()
})

test.each([
  ["a PNG", pngHeader(3, 2), [2 * (1 + 3 * 4)]],
  ["a PNG of 1 bit a pixel", pngHeader(9, 2, 0, 1), [2 * (1 + 2)]],
  ["an interlaced PNG, by its Adam7 passes", pngHeader(3, 2, 6, 8, 1), [(1 + 4) + (1 + 4) + (1 + 4) + (1 + 3 * 4)]],
  ["an APNG with a later frame", [...pngHeader(3, 2), ...pngChunk("IDAT", [1]), ...frameControl(1, 1), ...pngChunk("fdAT", [0, 0, 0, 1, 2])], [2 * (1 + 3 * 4), 1 + 4]]
])("the rows of %s inflate to the bytes its header declares", (_, head, sizes) => {
  const bytes = new Uint8Array([...head, ...pngChunk("IDAT", [1]), ...pngChunk("IEND", [])])
  expect(pngStreams(bytes)?.map(({ inflated }) => inflated)).toEqual(sizes)
})

test("a PNG of a colour type it does not define has no rows to inflate", () => {
  expect(pngStreams(new Uint8Array([...pngHeader(3, 2, 5), ...pngChunk("IDAT", [1]), ...pngChunk("IEND", [])]))).toBeNull()
})
