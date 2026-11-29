import { afterEach, expect, spyOn, test } from "bun:test"
import { deflateSync } from "node:zlib"

import { BROKEN_PNG_URL, PNG_URL } from "#web/test/excalidraw"
import type { ImageType } from "@/drawing/image-size"
import { undecodedImages } from "./drawing-images"

const SIGNATURE = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])
/** The bytes each row of a 2 pixel wide RGBA PNG inflates to: a filter byte and four per pixel. */
const ROW_BYTES = 1 + 2 * 4
/** A GIF of one 1 by 1 frame. */
const GIF_URL = "data:image/gif;base64,R0lGODlhAQABAAAAACwAAAAAAQABAAACAkQBADs="
const spies: { mockRestore: () => void }[] = []

afterEach(() => {
  for (const spy of spies.splice(0)) spy.mockRestore()
})

function u32(value: number): Buffer {
  const bytes = Buffer.alloc(4)
  bytes.writeUInt32BE(value)
  return bytes
}

function chunk(type: string, body: Uint8Array): Buffer {
  return Buffer.concat([u32(body.length), Buffer.from(type), body, u32(0)])
}

/** A PNG of 2 by 1 RGBA pixels whose image data inflates to `rows`, followed by `frames`. */
function png(rows: Uint8Array, ...frames: Buffer[]): string {
  return pngOf([chunk("IDAT", deflateSync(rows)), ...frames])
}

/** An APNG of 2 by 1 RGBA pixels whose image is its first frame, with data that inflates to
 * `rows`, followed by `frames`. */
function animated(rows: Uint8Array, ...frames: Buffer[]): string {
  return pngOf([chunk("fcTL", frameControl(0)), chunk("IDAT", deflateSync(rows)), ...frames])
}

function pngOf(chunks: Buffer[]): string {
  const header = Buffer.concat([u32(2), u32(1), Buffer.from([8, 6, 0, 0, 0])])
  const bytes = Buffer.concat([SIGNATURE, chunk("IHDR", header), ...chunks, chunk("IEND", Buffer.alloc(0))])
  return `data:image/png;base64,${bytes.toString("base64")}`
}

/** An APNG frame of 2 by 1 pixels whose data inflates to `rows`. */
function frame(rows: Uint8Array): Buffer {
  return Buffer.concat([chunk("fcTL", frameControl(1)), chunk("fdAT", Buffer.concat([u32(2), deflateSync(rows)]))])
}

/** The control of an APNG frame of 2 by 1 pixels numbered `sequence`. */
function frameControl(sequence: number): Buffer {
  return Buffer.concat([u32(sequence), u32(2), u32(1), u32(0), u32(0), Buffer.alloc(6)])
}

/** The ids of the images of `urls` that do not decode, each priced at `pixels`. */
function undecoded(urls: Record<string, string>, pixels = 2): Promise<Set<string>> {
  const files = Object.fromEntries(Object.entries(urls).map(([id, dataURL]) => [id, { id, mimeType: mimeType(dataURL), dataURL }]))
  const size = (dataURL: string) => ({ type: mimeType(dataURL), width: pixels, height: 1, bytes: 0, frames: 1, scans: 0, inflated: 0, interlaced: false })
  return undecodedImages({ files, images: new Map(Object.entries(urls).map(([id, dataURL]) => [id, { size: size(dataURL), elements: 1 }])) })
}

function mimeType(dataURL: string): ImageType {
  return dataURL.slice("data:".length, dataURL.indexOf(";")) as ImageType
}

test("whole images decode", async () => {
  expect(await undecoded({ whole: PNG_URL, built: png(Buffer.alloc(ROW_BYTES)), animated: png(Buffer.alloc(ROW_BYTES), frame(Buffer.alloc(ROW_BYTES))), gif: GIF_URL })).toEqual(new Set())
})

test.each([
  ["image data that does not inflate", BROKEN_PNG_URL],
  ["image data short of its rows", png(Buffer.alloc(ROW_BYTES - 1))],
  ["image data past its rows", png(Buffer.alloc(ROW_BYTES + 1))],
  ["a first frame short of its rows, shown in place of its image", png(Buffer.alloc(ROW_BYTES), frame(Buffer.alloc(ROW_BYTES - 1)))],
  ["a first frame short of its rows, held in its image data", animated(Buffer.alloc(ROW_BYTES - 1), frame(Buffer.alloc(ROW_BYTES)))]
])("a PNG with %s does not decode, which some browsers draw blank without failing", async (_, url) => {
  expect(await undecoded({ broken: url, whole: PNG_URL })).toEqual(new Set(["broken"]))
})

test("an APNG whose image is its first frame decodes though a later frame is broken: browsers draw the first frame alone", async () => {
  expect(await undecoded({ animated: animated(Buffer.alloc(ROW_BYTES), frame(Buffer.alloc(ROW_BYTES - 1))) })).toEqual(new Set())
})

test("an image the browser refuses does not decode", async () => {
  spies.push(spyOn(globalThis, "createImageBitmap").mockRejectedValue(new Error("The source image could not be decoded.")))
  expect(await undecoded({ gif: GIF_URL })).toEqual(new Set(["gif"]))
})

test("an image that decodes to more pixels than it was priced at does not decode", async () => {
  expect(await undecoded({ whole: PNG_URL }, 1)).toEqual(new Set(["whole"]))
})
