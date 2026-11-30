import { expect, test } from "bun:test"

import { imageSize, svgSize } from "./image-size"

const WIDE = { width: 300, height: 200 }

const ascii = (text: string) => [...text].map(char => char.charCodeAt(0))
const u16le = (value: number) => [value & 0xff, value >>> 8]
const u16be = (value: number) => [value >>> 8, value & 0xff]
const u24le = (value: number) => [value & 0xff, (value >>> 8) & 0xff, value >>> 16]
const u32le = (value: number) => [...u16le(value & 0xffff), ...u16le(value >>> 16)]
const u32be = (value: number) => [...u16be(value >>> 16), ...u16be(value & 0xffff)]
const zeros = (count: number) => Array<number>(count).fill(0)

const png = ({ width, height }: { width: number; height: number }) => [0x89, ...ascii("PNG\r\n\x1a\n"), ...u32be(13), ...ascii("IHDR"), ...u32be(width), ...u32be(height), 8, 6, 0, 0, 0, ...zeros(4)]
const jpeg = (frame: number) => [0xff, 0xd8, 0xff, 0xe0, ...u16be(16), ...ascii("JFIF\0"), ...zeros(9), 0xff, 0xff, 0xff, frame, ...u16be(17), 8, ...u16be(WIDE.height), ...u16be(WIDE.width), 3, ...zeros(9)]
const riff = (chunk: string, body: number[]) => [...ascii("RIFF"), ...u32le(4 + 8 + body.length), ...ascii("WEBP"), ...ascii(chunk), ...u32le(body.length), ...body]
const box = (type: string, body: number[]) => [...u32be(8 + body.length), ...ascii(type), ...body]
/** A GIF whose screen is 10 × 10 after a two-colour table, with a comment, then one frame of
 * 20 × 4 from (5, 0), which reaches past it. */
const GIF = [
  ...ascii("GIF89a"), ...u16le(10), ...u16le(10), 0x80, 0, 0, ...zeros(6),
  0x21, 0xfe, 2, ...ascii("hi"), 0,
  0x2c, ...u16le(5), ...u16le(0), ...u16le(20), ...u16le(4), 0, 2, 2, 0x4c, 0x01, 0, 0x3b,
]

test.each<[string, number[], { width: number; height: number } | null]>([
  ["a PNG", png(WIDE), WIDE],
  ["a baseline JPEG after an APP segment and fill bytes", jpeg(0xc0), WIDE],
  ["a progressive JPEG", jpeg(0xc2), WIDE],
  ["a GIF frame reaching past its screen", GIF, { width: 25, height: 10 }],
  ["a lossy WebP", riff("VP8 ", [0, 0, 0, 0x9d, 0x01, 0x2a, ...u16le(WIDE.width), ...u16le(WIDE.height), ...zeros(4)]), WIDE],
  ["a lossless WebP", riff("VP8L", [0x2f, ...u32le((WIDE.width - 1) | ((WIDE.height - 1) << 14)), 0]), WIDE],
  ["an extended WebP", riff("VP8X", [...zeros(4), ...u24le(WIDE.width - 1), ...u24le(WIDE.height - 1)]), WIDE],
  ["a BMP stored top down", [...ascii("BM"), ...zeros(12), ...u32le(40), ...u32le(WIDE.width), ...u32le(-WIDE.height >>> 0), ...zeros(28)], WIDE],
  ["a BMP with the core header", [...ascii("BM"), ...zeros(12), ...u32le(12), ...u16le(WIDE.width), ...u16le(WIDE.height), ...zeros(4)], WIDE],
  ["an icon holding a PNG larger than its entry says", [0, 0, 1, 0, ...u16le(1), 0, 0, 0, 0, ...zeros(4), ...u32le(33), ...u32le(22), ...png({ width: 512, height: 512 })], { width: 512, height: 512 }],
  ["an AVIF", [...box("ftyp", [...ascii("avif"), ...zeros(4)]), ...box("meta", [...zeros(4), ...box("iprp", box("ipco", box("ispe", [...zeros(4), ...u32be(WIDE.width), ...u32be(WIDE.height)])))])], WIDE],
  ["a PNG cut short", png(WIDE).slice(0, 18), null],
  ["a PNG that declares no pixels", png({ width: 0, height: 10 }), null],
  ["text", ascii("not an image"), null],
])("the size of %s", (_, bytes, size) => {
  expect(imageSize(new Uint8Array(bytes))).toEqual(size)
})

test.each<[string, string, { width: number; height: number } | null]>([
  ["width and height", '<svg width="300" height="200px" stroke-width="9">', WIDE],
  ["absolute units", '<svg width="2in" height="72pt">', { width: 192, height: 96 }],
  ["a width and a viewBox", '<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg" width="600" viewBox="0 0 3 2">', { width: 600, height: 400 }],
  ["a viewBox alone", '<svg viewBox="0,0 300 200">', WIDE],
  ["a size in percent without a viewBox", '<svg width="100%" height="100%">', null],
  ["no size", '<svg xmlns="http://www.w3.org/2000/svg"><rect width="4" height="4"/></svg>', null],
  ["no svg element", "<html></html>", null],
])("an SVG's size from %s", (_, svg, size) => {
  expect(svgSize(svg)).toEqual(size)
})
