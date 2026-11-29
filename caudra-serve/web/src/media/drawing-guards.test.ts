import { expect, test } from "bun:test"

import { BROKEN_PNG_URL, PNG_URL } from "#web/test/excalidraw"
import { DRAWING_LIMITS } from "@/drawing/limits"
import { dropRefusal, ImageGate, sceneRefusal, type Placed } from "./drawing-guards"
import { DROP_REFUSED, IMAGE_REFUSED, SCENE_REFUSED } from "./drawing-words"

const PNG = "image/png"
const PNG_SIGNATURE = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]
const BOX: Placed = { id: "box", type: "rectangle" }
const PHOTO: Placed = { id: "photo", type: "image", fileId: "photo" }
/** Rectangles enough that a picture of them costs past the work limit. */
const CROWD = Math.ceil(DRAWING_LIMITS.work / 200)
const UNREAD = () => {
  throw new Error("read the file")
}

const file = (type: string) => ({ type })

test.each<[string, { type: string }[], string | null]>([
  ["image files", [file(PNG), file("image/jpeg"), file("image/gif"), file("image/webp")], null],
  ["no file, as a link or text carries", [], DROP_REFUSED],
  ["an SVG", [file("image/svg+xml")], IMAGE_REFUSED],
  ["a library", [file("application/vnd.excalidrawlib+json")], IMAGE_REFUSED],
  ["an image beside a drawing file", [file(PNG), file("application/vnd.excalidraw+json")], IMAGE_REFUSED],
])("a drop of %s", (_, files, refusal) => {
  expect(dropRefusal(files)).toBe(refusal)
})

test.each<[string, string, string | null]>([
  ["a PNG", PNG, null],
  ["a PNG that holds a whole drawing", PNG, SCENE_REFUSED],
  ["a JPEG whose bytes name a drawing", "image/jpeg", null],
])("a dropped file read as %s", async (name, type, refusal) => {
  const chunk = refusal === null && type === PNG ? "tEXtComment" : "tEXtapplication/vnd.excalidraw+json"
  const bytes = new Uint8Array([...PNG_SIGNATURE, ...new TextEncoder().encode(chunk)])
  expect(await sceneRefusal([new File([bytes], name, { type })])).toBe(refusal)
})

/** The file a scene of `elements` holding `files` saves as, padded with spaces to `bytes`. */
function fileOf(elements: readonly Placed[], files: object, bytes = 0): string {
  const shapes = elements.map((element) => ({ x: 0, y: 0, width: 100, height: 60, ...element }))
  return JSON.stringify({ type: "excalidraw", version: 2, source: "test", elements: shapes, appState: {}, files }).padEnd(bytes)
}

/** A PNG whose chunks run whole, declaring `width` by `height` pixels it never decodes to. */
function declaredPng(width: number, height: number): string {
  const big32 = (value: number) => [value >>> 24, (value >>> 16) & 0xff, (value >>> 8) & 0xff, value & 0xff]
  const chunk = (type: string, body: number[]) => [...big32(body.length), ...[...type].map((letter) => letter.charCodeAt(0)), ...body, 0, 0, 0, 0]
  const bytes = [...PNG_SIGNATURE, ...chunk("IHDR", [...big32(width), ...big32(height), 8, 6, 0, 0, 0]), ...chunk("IDAT", [0]), ...chunk("IEND", [])]
  return `data:${PNG};base64,${Buffer.from(bytes).toString("base64")}`
}

/** What the gate refuses once a scene of `BOX` and `others` adds `PHOTO` showing `dataURL`, its file
 * padded to `bytes`. */
async function refusedAdding(dataURL: string, { others = [], bytes = 0 }: { others?: Placed[]; bytes?: number } = {}): Promise<string[]> {
  const gate = new ImageGate()
  const opened = [BOX, ...others]
  await gate.refused(opened, {}, UNREAD)
  const files = { photo: { id: "photo", mimeType: PNG, dataURL } }
  const added = [...opened, PHOTO]
  return [...(await gate.refused(added, files, () => fileOf(added, files, bytes)))]
}

test.each<[string, string, { others?: Placed[]; bytes?: number }, string[]]>([
  ["one the drawing takes", PNG_URL, {}, []],
  ["one that takes the file past the bytes limit", PNG_URL, { bytes: DRAWING_LIMITS.bytes + 1 }, [PHOTO.id]],
  ["one that takes a picture past the work limit", PNG_URL, { others: Array.from({ length: CROWD }, (_, at) => ({ ...BOX, id: `box-${at}` })) }, [PHOTO.id]],
  ["one past the pixels an image may decode to", declaredPng(DRAWING_LIMITS.imagePixels, 2), {}, [PHOTO.id]],
  ["one this browser does not decode whole", BROKEN_PNG_URL, {}, [PHOTO.id]],
])("adding an image to an editor's drawing: %s", async (_, dataURL, scene, refused) => {
  expect(await refusedAdding(dataURL, scene)).toEqual(refused)
})

test("the images a drawing opens with, and an image already shown, are never checked again", async () => {
  const gate = new ImageGate()
  const files = { photo: { id: "photo", mimeType: PNG, dataURL: BROKEN_PNG_URL } }

  expect([...(await gate.refused([BOX, PHOTO], files, UNREAD))]).toEqual([])
  expect([...(await gate.refused([BOX, PHOTO], files, UNREAD))]).toEqual([])
})

test("an image element shows nothing to check until its file is in the scene", async () => {
  const gate = new ImageGate()
  await gate.refused([BOX], {}, UNREAD)

  expect([...(await gate.refused([BOX, PHOTO], {}, UNREAD))]).toEqual([])
  expect([...(await gate.refused([BOX, { ...PHOTO, isDeleted: true }], { photo: {} }, UNREAD))]).toEqual([])
})
