import { expect, test } from "bun:test"

import { Refused, type Send } from "@/lib/api"
import type { DrawingMedia } from "@/media/model"
import { SESSION_FIELD } from "@/media/source"
import { CONTENT_HASH_HEADER, NOT_TEXT, readDrawing, TOO_LARGE_FILE, type DrawingTarget } from "./file"
import { DRAWING_LIMITS } from "./limits"
import { BYTE_ORDER, openDrawing } from "./scene"

const ROOT = "/project"
const NAME = "flow.excalidraw"
const WORKTREE = "w1"
const SESSION = "s1"
const [STORED, OTHER] = ["a", "b"].map((digit) => digit.repeat(64))
const TEXT = '{"type":"excalidraw","elements":[]}'
const NOT_FOUND = 404
const MISSING = "Not found."
const MEDIA_ROUTE = "/media/"
const BYTE_ORDER_MARK = "\ufeff"
const BYTE_ORDER_MARK_BYTES = 3
const CHUNK = new Uint8Array(1024 * 1024).fill(0x20)
const TARGET: DrawingTarget = { tree: { id: WORKTREE, root: ROOT }, session: SESSION }
const STORED_ITEM: DrawingMedia = { kind: "drawing", title: NAME, source: { type: "media", sha256: STORED, bytes: TEXT.length }, path: `${ROOT}/${NAME}` }
const FILE_ITEM: DrawingMedia = { kind: "drawing", title: NAME, source: { type: "file", path: NAME, worktreeId: WORKTREE } }

/** A server whose media store holds `stored` and whose worktree file holds `file`, refusing what it
 * lacks as the server does, with the paths it was asked for. */
function server({ stored, file }: { stored?: string; file?: { body: string | Uint8Array<ArrayBuffer>; hash: string } }) {
  const asked: string[] = []
  const send: Send = async (path) => {
    asked.push(path)
    const body = path.includes(MEDIA_ROUTE) ? stored : file?.body
    if (body === undefined) throw new Refused(MISSING, NOT_FOUND)
    return new Response(body, { headers: file ? { [CONTENT_HASH_HEADER]: file.hash } : {} })
  }
  return { send, asked }
}

test("a worktree drawing reads as its file is now, under the hash the server read it at", async () => {
  const { send } = server({ file: { body: TEXT, hash: OTHER } })
  expect(await readDrawing(FILE_ITEM, TARGET, send)).toEqual({ text: TEXT, bytes: TEXT.length, hash: OTHER })
})

test("a stored version reads from the media store in the session that shows it", async () => {
  const { send, asked } = server({ stored: TEXT })
  expect(await readDrawing(STORED_ITEM, TARGET, send)).toEqual({ text: TEXT, bytes: TEXT.length, hash: STORED })
  expect(asked).toHaveLength(1)
  expect(new URLSearchParams(asked[0].split("?")[1]).get(SESSION_FIELD)).toBe(SESSION)
})

test("a stored version no saved session names yet reads from its file while the file holds that version", async () => {
  const { send, asked } = server({ file: { body: TEXT, hash: STORED } })
  expect(await readDrawing(STORED_ITEM, TARGET, send)).toEqual({ text: TEXT, bytes: TEXT.length, hash: STORED })
  expect(asked).toHaveLength(2)
})

test("a stored version the store lacks does not read once its file holds another version", async () => {
  const { send } = server({ file: { body: TEXT, hash: OTHER } })
  await expect(readDrawing(STORED_ITEM, TARGET, send)).rejects.toThrow(MISSING)
})

test("a file that is not UTF-8 text does not read as a drawing", async () => {
  const { send } = server({ file: { body: new Uint8Array([0x7b, 0xff, 0x7d]), hash: OTHER } })
  await expect(readDrawing(FILE_ITEM, TARGET, send)).rejects.toThrow(NOT_TEXT)
})

test("a file keeps its byte order mark, which keeps it from opening as the drawing module refuses it", async () => {
  const marked = `${BYTE_ORDER_MARK}${TEXT}`
  const { send } = server({ file: { body: marked, hash: OTHER } })
  const file = await readDrawing(FILE_ITEM, TARGET, send)
  expect(file).toEqual({ text: marked, bytes: TEXT.length + BYTE_ORDER_MARK_BYTES, hash: OTHER })
  expect(openDrawing(file.text, file.bytes)).toEqual({ refused: BYTE_ORDER })
})

test("a file at the drawing limit reads whole, and one a byte longer does not read", async () => {
  const read = (bytes: number) => readDrawing(FILE_ITEM, TARGET, server({ file: { body: " ".repeat(bytes), hash: OTHER } }).send)
  expect((await read(DRAWING_LIMITS.bytes)).bytes).toBe(DRAWING_LIMITS.bytes)
  await expect(read(DRAWING_LIMITS.bytes + 1)).rejects.toThrow(TOO_LARGE_FILE)
})

test("a file past the drawing limit stops reading there and does not read as a drawing", async () => {
  let pulled = 0
  const endless = new ReadableStream<Uint8Array>({
    pull(controller) {
      pulled += CHUNK.byteLength
      controller.enqueue(CHUNK)
    }
  })
  const send: Send = async () => new Response(endless, { headers: { [CONTENT_HASH_HEADER]: OTHER } })
  await expect(readDrawing(FILE_ITEM, TARGET, send)).rejects.toThrow(TOO_LARGE_FILE)
  expect(pulled).toBeLessThanOrEqual(DRAWING_LIMITS.bytes + 2 * CHUNK.byteLength)
})
