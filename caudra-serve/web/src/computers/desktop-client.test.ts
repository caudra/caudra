import { expect, test } from "bun:test"

import type { DesktopFrameHeader } from "@/computers/desktop"
import { decodeDesktopFrame } from "./desktop-client"

const JPEG = [0xff, 0xd8, 0xff]
const HEADER: DesktopFrameHeader = { seq: 3, ts: 1, width: 1280, height: 800, level: 0, still: false, rect: [10, 20, 30, 40], codec: "jpeg" }

/** A binary frame as the server sends it: a big-endian header length, the JSON header, then the JPEG. */
function frameBytes(header: object): Uint8Array {
  const json = new TextEncoder().encode(JSON.stringify(header))
  const bytes = new Uint8Array(4 + json.length + JPEG.length)
  new DataView(bytes.buffer).setUint32(0, json.length)
  bytes.set(json, 4)
  bytes.set(JPEG, 4 + json.length)
  return bytes
}

test("a desktop frame carries the rectangle its JPEG covers", () => {
  const frame = decodeDesktopFrame(frameBytes(HEADER))
  expect(frame?.header).toEqual(HEADER)
  expect([...frame!.jpeg]).toEqual(JPEG)
})

test("a lossless still says it is a PNG", () => {
  const still: DesktopFrameHeader = { ...HEADER, still: true, codec: "png" }
  expect(decodeDesktopFrame(frameBytes(still))?.header).toEqual(still)
})

test.each<[string, object]>([
  ["a frame without its rectangle", { ...HEADER, rect: undefined }],
  ["a frame without its codec", { ...HEADER, codec: undefined }],
  ["a frame in a codec the client does not decode", { ...HEADER, codec: "webp" }],
])("%s is refused", (_, header) => {
  expect(decodeDesktopFrame(frameBytes(header))).toBeNull()
})
