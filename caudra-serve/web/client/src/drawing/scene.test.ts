import { expect, test } from "bun:test"
import { readFileSync } from "node:fs"

import { emptyScene, IMAGE_ELSEWHERE, MAX_DRAWING_BYTES, MAX_DRAWING_ELEMENTS, openDrawing, OTHER_BINDINGS, TOO_LARGE, UNADDRESSED, UNKNOWN_TYPES, type OpenedDrawing } from "./scene"

/** A file excalidraw.com saved on 2026-11-25, which the `drawing` module's tests read too. */
const EXCALIDRAW_COM = readFileSync(new URL("../../../../../caudra-agent/src/code/drawing/testdata/excalidraw-com.excalidraw", import.meta.url), "utf8")
const BOX = { id: "box", type: "rectangle", x: 0, y: 0, width: 100, height: 60 }
const PICTURE = { ...BOX, id: "picture", type: "image", fileId: "photo" }
const HELD_IMAGE = { id: "photo", mimeType: "image/png", dataURL: "data:image/png;base64,iVBORw0KGgo=" }

function drawing(elements: unknown[], fields: Record<string, unknown> = {}): string {
  return JSON.stringify({ type: "excalidraw", version: 2, source: "test", elements, appState: {}, files: {}, ...fields })
}

function opened(text: string): OpenedDrawing {
  return openDrawing(text, new TextEncoder().encode(text).length)
}

test("a drawing excalidraw.com saves opens whole and writable, sticky note and bindings included", () => {
  const result = opened(EXCALIDRAW_COM)
  if (!("scene" in result)) throw new Error(result.refused)
  expect(result.readOnly).toEqual([])
  expect(result.scene.elements.map((element) => element.type)).toEqual(["rectangle", "text", "stickynote", "text", "arrow"])
  expect(result.scene.background).toBe("#ffffff")
})

test.each([
  ["over the byte bound", drawing([BOX]), MAX_DRAWING_BYTES + 1, TOO_LARGE],
  ["not JSON", "{", 1, "it is not an Excalidraw drawing: "],
  ["a list", "[]", 2, "it is not an Excalidraw drawing: the file is not a JSON object"],
  ["of another type", JSON.stringify({ type: "excalidrawlib", elements: [] }), 1, 'it is not an Excalidraw drawing: its type is not "excalidraw"'],
  ["without elements", JSON.stringify({ type: "excalidraw" }), 1, "it is not an Excalidraw drawing: it has no elements list"],
  ["with an element that is no object", drawing([BOX, 1]), 1, "it is not an Excalidraw drawing: an element is not a JSON object"],
  ["over the element bound", drawing(Array.from({ length: MAX_DRAWING_ELEMENTS + 1 }, (_, index) => ({ ...BOX, id: `${index}` }))), 1, `it holds ${MAX_DRAWING_ELEMENTS + 1} elements, over the ${MAX_DRAWING_ELEMENTS}-element limit`],
])("a file %s does not open", (_, text, size, reason) => {
  const result = openDrawing(text, size)
  if (!("refused" in result)) throw new Error("the file opened")
  expect(result.refused).toStartWith(reason)
})

test("element types the pinned editor drops keep the whole drawing from drawing, named a few at a time", () => {
  const kinds = ["widget", "gizmo", "z".repeat(300), "b", "c", "a"]
  const result = opened(drawing([BOX, ...kinds.map((type, index) => ({ ...BOX, id: `${index}`, type }))]))
  expect(result).toEqual({ refused: `${UNKNOWN_TYPES}: "a", "b", "c", "gizmo", "widget", and 1 more` })
  const long = opened(drawing([{ ...BOX, type: "z".repeat(300) }]))
  expect(long).toEqual({ refused: `${UNKNOWN_TYPES}: "${"z".repeat(200)}…"` })
})

test.each([
  ["a newer format version", drawing([BOX], { version: 3 }), ["it is format version 3, and this build writes only version 2"]],
  ["no format version", drawing([BOX], { version: undefined }), ["it is format version none, and this build writes only version 2"]],
  ["0.18.1 bindings", drawing([BOX, { ...BOX, id: "arrow", type: "arrow", startBinding: { elementId: "box", focus: 0, gap: 1 } }]), [OTHER_BINDINGS]],
  ["an element without an id", drawing([{ ...BOX, id: "" }]), [UNADDRESSED]],
  ["two elements with one id", drawing([BOX, BOX]), [UNADDRESSED]],
  ["every problem", drawing([BOX, { ...BOX, startBinding: { elementId: "box", gap: 1 } }], { version: "2" }), ['it is format version "2", and this build writes only version 2', OTHER_BINDINGS, UNADDRESSED]],
])("a drawing with %s draws but stays read-only", (_, text, reasons) => {
  const result = opened(text)
  if (!("scene" in result)) throw new Error(result.refused)
  expect(result.readOnly).toEqual(reasons)
})

test("a drawing that holds its images as data draws them", () => {
  const result = opened(drawing([PICTURE], { files: { photo: HELD_IMAGE } }))
  if (!("scene" in result)) throw new Error(result.refused)
  expect(result.scene.files).toEqual({ photo: HELD_IMAGE })
})

test.each([
  ["at an address", { ...HELD_IMAGE, dataURL: "https://example.com/photo.png" }],
  ["without an address", { id: "photo", mimeType: "image/png" }],
  ["that is no object", "photo"],
])("a drawing that names an image %s does not draw, so drawing it never fetches one", (_, image) => {
  expect(opened(drawing([PICTURE], { files: { photo: image } }))).toEqual({ refused: IMAGE_ELSEWHERE })
})

test("a drawing without settings draws on white, and only deleted elements draw nothing", () => {
  const result = opened(JSON.stringify({ type: "excalidraw", elements: [{ ...BOX, isDeleted: true }] }))
  if (!("scene" in result)) throw new Error(result.refused)
  expect(result.scene).toMatchObject({ background: "#ffffff", files: {} })
  expect(emptyScene(result.scene)).toBe(true)
  const shown = opened(drawing([BOX], { appState: { viewBackgroundColor: "#fdf6e3" } }))
  if (!("scene" in shown)) throw new Error(shown.refused)
  expect(shown.scene.background).toBe("#fdf6e3")
  expect(emptyScene(shown.scene)).toBe(false)
})
