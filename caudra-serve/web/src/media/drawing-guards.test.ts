import { expect, test } from "bun:test"

import { dropRefusal, sceneRefusal } from "./drawing-guards"
import { DROP_REFUSED, IMAGE_REFUSED, SCENE_REFUSED } from "./drawing-words"

const PNG = "image/png"
const PNG_SIGNATURE = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]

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
