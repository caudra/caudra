import { afterEach, beforeEach, expect, spyOn, test } from "bun:test"

import { MAX_IMAGE_BYTES, type ImageAttachment } from "@/composer/draft"
import type { Mark } from "@/annotate/marks"
import { MARKED_IMAGE_TOO_LARGE, withMarks } from "./render"

const IMAGE: ImageAttachment = {
  id: "shot",
  kind: "image",
  name: "shot.png",
  size: 3,
  mimeType: "image/png",
  data: "YWJj",
  elements: [{ tag: "main", selector: "main", text: "", box: { x: 0, y: 0, width: 64, height: 48 } }]
}
const BITMAP = { width: 64, height: 48 }
const MARKS: Mark[] = [{ kind: "rect", color: "red", size: "medium", x: 1, y: 2, width: 30, height: 20 }]
const bitmapDescriptor = Object.getOwnPropertyDescriptor(globalThis, "createImageBitmap")
const encoded: Record<string, number> = {}
const spies: ReturnType<typeof spyOn>[] = []

beforeEach(() => {
  const noop = () => {}
  spies.push(
    spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation((() =>
      new Proxy({}, { get: (target, key) => Reflect.get(target, key) ?? noop })) as unknown as HTMLCanvasElement["getContext"]),
    spyOn(HTMLCanvasElement.prototype, "toBlob").mockImplementation((done: BlobCallback, type = "image/png") =>
      done(new Blob([new Uint8Array(encoded[type])], { type }))
    )
  )
  Object.defineProperty(globalThis, "createImageBitmap", {
    configurable: true,
    writable: true,
    value: async () => ({ ...BITMAP, close: noop })
  })
})

afterEach(() => {
  for (const spy of spies.splice(0)) spy.mockRestore()
  if (bitmapDescriptor) Object.defineProperty(globalThis, "createImageBitmap", bitmapDescriptor)
  else Reflect.deleteProperty(globalThis, "createImageBitmap")
})

test.each([
  ["a PNG within the limit stays a PNG", 10, 5, "image/png", 10],
  ["a PNG over the limit falls back to a JPEG", MAX_IMAGE_BYTES + 1, 7, "image/jpeg", 7]
])("%s", async (_, png, jpeg, mimeType, size) => {
  Object.assign(encoded, { "image/png": png, "image/jpeg": jpeg })
  const marked = await withMarks(IMAGE, MARKS)
  expect(marked).toMatchObject({ mimeType, size, elements: IMAGE.elements })
  expect(marked.marks).toEqual({ original: { mimeType: "image/png", data: "YWJj", size: 3 }, list: MARKS, ...BITMAP })
})

test("an image too large even as a JPEG is refused", async () => {
  Object.assign(encoded, { "image/png": MAX_IMAGE_BYTES + 1, "image/jpeg": MAX_IMAGE_BYTES + 1 })
  await expect(withMarks(IMAGE, MARKS)).rejects.toThrow(MARKED_IMAGE_TOO_LARGE)
})

test("marks drawn again start from the original, and removing them all restores it", async () => {
  Object.assign(encoded, { "image/png": 10, "image/jpeg": 5 })
  const once = await withMarks(IMAGE, MARKS)
  const twice = await withMarks(once, [...MARKS, ...MARKS])
  expect(twice.marks?.original).toEqual(once.marks!.original)
  expect(await withMarks(twice, [])).toEqual(IMAGE)
})
