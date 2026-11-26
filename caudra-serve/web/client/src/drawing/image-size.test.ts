import { expect, test } from "bun:test"

import { imageSize, type ImageSize } from "./image-size"

const PNG_SIGNATURE = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]

function url(bytes: number[], type = "image/png"): string {
  return `data:${type};base64,${Buffer.from(bytes).toString("base64")}`
}

const big32 = (value: number) => [value >>> 24, (value >>> 16) & 0xff, (value >>> 8) & 0xff, value & 0xff]
const big16 = (value: number) => [value >>> 8, value & 0xff]
const little16 = (value: number) => [value & 0xff, value >>> 8]
const little24 = (value: number) => [value & 0xff, (value >>> 8) & 0xff, value >>> 16]
const ascii = (text: string) => [...text].map((character) => character.charCodeAt(0))
const png = (width: number, height: number) => [...PNG_SIGNATURE, 0, 0, 0, 13, ...ascii("IHDR"), ...big32(width), ...big32(height), 8, 6, 0, 0, 0]
const riff = (chunk: number[]) => [...ascii("RIFF"), 0, 0, 0, 0, ...ascii("WEBP"), ...chunk]
const jpegSegment = (marker: number, body: number[]) => [0xff, marker, ...big16(body.length + 2), ...body]

test.each([
  ["a PNG", url(png(4000, 3000)), { type: "image/png", width: 4000, height: 3000 }],
  ["a PNG the URL calls another type", url(png(2, 1), "application/octet-stream"), { type: "image/png", width: 2, height: 1 }],
  ["a GIF", url([...ascii("GIF89a"), ...little16(640), ...little16(480), 0, 0, 0]), { type: "image/gif", width: 640, height: 480 }],
  ["a lossy WebP", url(riff([...ascii("VP8 "), 0, 0, 0, 0, 0, 0, 0, 0x9d, 0x01, 0x2a, ...little16(320), ...little16(200)])), { type: "image/webp", width: 320, height: 200 }],
  ["a lossless WebP", url(riff([...ascii("VP8L"), 0, 0, 0, 0, 0x2f, 0x3f, 0xc0, 0x31, 0x00])), { type: "image/webp", width: 64, height: 200 }],
  ["an extended WebP", url(riff([...ascii("VP8X"), 0, 0, 0, 0, 0, 0, 0, 0, ...little24(16_383), ...little24(9_999)])), { type: "image/webp", width: 16_384, height: 10_000 }],
  [
    "a JPEG whose size follows other segments",
    url([0xff, 0xd8, ...jpegSegment(0xe1, Array(300).fill(0)), ...jpegSegment(0xdb, Array(64).fill(1)), ...jpegSegment(0xc2, [8, ...big16(1080), ...big16(1920), 3])]),
    { type: "image/jpeg", width: 1920, height: 1080 }
  ]
] as const)("reads the size of %s from its header", (_, dataURL, size: ImageSize) => {
  expect(imageSize(dataURL)).toEqual(size)
})

test.each([
  ["an address", "https://example.com/photo.png"],
  ["text", "data:text/plain,hello"],
  ["an SVG", "data:image/svg+xml;base64,PHN2ZyB3aWR0aD0iMTAiLz4="],
  ["bytes of no image", url([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12])],
  ["a PNG cut before its size", url(png(10, 10).slice(0, 20))],
  ["a PNG of no pixels", url(png(0, 10))],
  ["a JPEG without a frame", url([0xff, 0xd8, ...jpegSegment(0xe0, [1, 2]), 0xff, 0xd9])],
  ["a JPEG whose segment runs past its end", url([0xff, 0xd8, 0xff, 0xe0, 0xff, 0xff])],
  ["base64 with stray characters", `data:image/png;base64,${Buffer.from(png(1, 1)).toString("base64").slice(0, -4)}$$$$`],
  ["a media type too long to be one", `data:image/png;${"x".repeat(300)};base64,${Buffer.from(png(1, 1)).toString("base64")}`]
])("reads no size from %s", (_, dataURL) => {
  expect(imageSize(dataURL)).toBeNull()
})
