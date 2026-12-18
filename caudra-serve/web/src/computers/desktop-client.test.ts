import { expect, test } from "bun:test"

import type { DesktopFrameHeader } from "@/computers/desktop"
import { decodeDesktopFrame } from "./desktop-client"

const JPEG = [0xff, 0xd8, 0xff]
const HEADER: DesktopFrameHeader = { seq: 3, ts: 1, width: 1280, height: 800, level: 0, still: false, rect: [10, 20, 30, 40] }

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

test("a frame without its rectangle is refused", () => {
  const { rect: _, ...whole } = HEADER
  expect(decodeDesktopFrame(frameBytes(whole))).toBeNull()
})
