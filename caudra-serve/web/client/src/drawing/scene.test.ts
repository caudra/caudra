import { expect, test } from "bun:test"
import { readFileSync } from "node:fs"

import { DRAWING_LIMITS } from "./limits"
import {
  AI_FRAMES,
  BYTE_ORDER,
  CROWDED,
  leftOutText,
  LONG_NAME,
  LONG_TEXT,
  NOT_DRAWING,
  openDrawing,
  OTHER_BINDINGS,
  OTHER_FILL,
  OUT_OF_BOUNDS,
  ROUGHNESS,
  STROKE_WIDTH,
  TOO_COMPLEX,
  TOO_LARGE,
  TOO_LONG,
  TOO_MANY_ELEMENTS,
  TOO_MANY_POINTS,
  UNADDRESSED,
  UNKNOWN_TYPES,
  type LeftOut,
  type OpenedDrawing
} from "./scene"

/** A file excalidraw.com saved on 2026-11-25, which the `drawing` module's tests read too. */
const EXCALIDRAW_COM = readFileSync(new URL("../../../../../caudra-agent/src/code/drawing/testdata/excalidraw-com.excalidraw", import.meta.url), "utf8")
/** Drawings at and past each limit with what opening them gives, which the `drawing` module's tests
 * read too. */
const LIMIT_CASES: LimitCase[] = JSON.parse(
  readFileSync(new URL("../../../../../caudra-agent/src/code/drawing/testdata/drawing-limits.json", import.meta.url), "utf8")
)
/** The reason each refusal a limit case expects names. */
const REFUSALS: Readonly<Record<string, string>> = {
  bytes: TOO_LARGE,
  byteOrderMark: BYTE_ORDER,
  elements: TOO_MANY_ELEMENTS,
  unknownType: UNKNOWN_TYPES,
  coordinate: OUT_OF_BOUNDS,
  linearSpan: TOO_LONG,
  points: TOO_MANY_POINTS,
  strokeWidth: STROKE_WIDTH,
  roughness: ROUGHNESS,
  fillStyle: OTHER_FILL,
  textBytes: LONG_TEXT,
  frameName: LONG_NAME,
  bindings: CROWDED,
  work: TOO_COMPLEX
}
const OPENS = "opens"
const BOX = { id: "box", type: "rectangle", x: 0, y: 0, width: 100, height: 60 }
const PICTURE = { ...BOX, id: "picture", type: "image", fileId: "photo" }
/** A PNG's signature and header, declaring 2 by 1 pixels. */
const PNG_URL = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAYAAAA="
const HELD_IMAGE = { id: "photo", mimeType: "image/png", dataURL: PNG_URL }
const GENERATED_PAGE = { generationData: { status: "done", html: "<p>hi</p>" } }

interface LimitCase {
  name: string
  elements: unknown
  files?: object
  prefix?: string
  bytes?: number
  expect: string
  omitted?: Partial<Record<LeftOut, number>>
}

function drawing(elements: unknown[], fields: Record<string, unknown> = {}): string {
  return JSON.stringify({ type: "excalidraw", version: 2, source: "test", elements, appState: {}, files: {}, ...fields })
}

function opened(text: string): OpenedDrawing {
  return openDrawing(text, new TextEncoder().encode(text).length)
}

function scene(text: string) {
  const result = opened(text)
  if ("refused" in result) throw new Error(result.refused)
  return result
}

/** `value` with each `{ repeat, times }` in it replaced by `times` copies of `repeat` joined. */
function expanded(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(expanded)
  if (typeof value !== "object" || value === null) return value
  if ("repeat" in value && "times" in value && typeof value.times === "number") {
    const repeated = expanded(value.repeat)
    return typeof repeated === "string" ? repeated.repeat(value.times) : Array.from({ length: value.times }, () => repeated).flat()
  }
  return Object.fromEntries(Object.entries(value).map(([key, field]) => [key, expanded(field)]))
}

test("a drawing excalidraw.com saves opens whole and writable, sticky note and bindings included", () => {
  const { scene: shown, readOnly, omitted } = scene(EXCALIDRAW_COM)
  expect(readOnly).toEqual([])
  expect(omitted).toEqual([])
  expect(shown.elements.map((element) => element.type)).toEqual(["rectangle", "text", "stickynote", "text", "arrow"])
  expect(shown.background).toBe("#ffffff")
})

test.each(LIMIT_CASES.map((limitCase) => [limitCase.name, limitCase] as const))("%s gives what the drawing module expects", (_, limitCase) => {
  const text = `${limitCase.prefix ?? ""}${drawing(expanded(limitCase.elements) as unknown[], { files: expanded(limitCase.files ?? {}) })}`
  const result = opened(limitCase.bytes === undefined ? text : text.padEnd(limitCase.bytes))
  if (limitCase.expect !== OPENS) {
    if (!("refused" in result)) throw new Error("the file opened")
    expect(result.refused).toContain(REFUSALS[limitCase.expect])
    return
  }
  if ("refused" in result) throw new Error(result.refused)
  const omitted = Object.entries(limitCase.omitted ?? {}).map(([kind, count]) => leftOutText(kind as LeftOut, count))
  expect(result.omitted).toEqual(omitted)
  expect(result.readOnly).toEqual(expect.arrayContaining(omitted))
})

test("the shared limit cases refuse past every limit the gate refuses for", () => {
  const refused = new Set(LIMIT_CASES.map((limitCase) => limitCase.expect))
  expect(Object.keys(REFUSALS).filter((reason) => !refused.has(reason))).toEqual([])
  expect(Object.keys(REFUSALS).filter((reason) => !(reason in DRAWING_LIMITS))).toEqual(["byteOrderMark", "unknownType", "fillStyle"])
})

test.each([
  ["not JSON", "{", `${NOT_DRAWING}: `],
  ["a list", "[]", `${NOT_DRAWING}: the file is not a JSON object`],
  ["of another type", JSON.stringify({ type: "excalidrawlib", elements: [] }), `${NOT_DRAWING}: its type is not "excalidraw"`],
  ["without elements", JSON.stringify({ type: "excalidraw" }), `${NOT_DRAWING}: it has no elements list`],
  ["with an element that is no object", drawing([BOX, 1]), `${NOT_DRAWING}: an element is not a JSON object`]
])("a file %s does not open", (_, text, reason) => {
  const result = opened(text)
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

test("a refusal names the element by its id, cut short", () => {
  expect(opened(drawing([{ ...BOX, id: "x".repeat(300), strokeWidth: -1 }]))).toEqual({ refused: `element "${"x".repeat(200)}…" ${STROKE_WIDTH}` })
  expect(opened(drawing([{ ...BOX, id: 7, roughness: 11 }]))).toEqual({ refused: `element without an id ${ROUGHNESS}` })
})

test.each([
  ["a newer format version", drawing([BOX], { version: 3 }), ["it is format version 3, and this build writes only version 2"]],
  ["no format version", drawing([BOX], { version: undefined }), ["it is format version none, and this build writes only version 2"]],
  ["a format version that is text", drawing([BOX], { version: "v".repeat(300) }), [`it is format version "${"v".repeat(200)}…", and this build writes only version 2`]],
  ["a format version that is a list", drawing([BOX], { version: [2] }), ["it is format version a list, and this build writes only version 2"]],
  ["a format version that is an object", drawing([BOX], { version: { major: 2 } }), ["it is format version an object, and this build writes only version 2"]],
  ["0.18.1 bindings", drawing([BOX, { ...BOX, id: "arrow", type: "arrow", startBinding: { elementId: "box", focus: 0, gap: 1 } }]), [OTHER_BINDINGS]],
  ["an element without an id", drawing([{ ...BOX, id: "" }]), [UNADDRESSED]],
  ["two elements with one id", drawing([BOX, BOX]), [UNADDRESSED]],
  ["an AI frame", drawing([BOX, { ...BOX, id: "ai", type: "magicframe" }]), [AI_FRAMES]],
  [
    "every problem",
    drawing([BOX, { ...BOX, startBinding: { elementId: "box", gap: 1 } }], { version: "2" }),
    ['it is format version "2", and this build writes only version 2', OTHER_BINDINGS, UNADDRESSED]
  ]
])("a drawing with %s draws but stays read-only", (_, text, reasons) => {
  expect(scene(text).readOnly).toEqual(reasons)
})

test("a format version nested past any stack opens without throwing", () => {
  const depth = 100_000
  const text = `{"type":"excalidraw","version":${"[".repeat(depth)}${"]".repeat(depth)},"elements":[]}`
  const result = opened(text)
  const reasons = "refused" in result ? [result.refused] : result.readOnly
  expect(reasons).toHaveLength(1)
  expect(reasons[0].length).toBeLessThan(300)
})

test("a drawing that holds its images draws them, typed as their bytes are", () => {
  const { scene: shown, omitted, readOnly } = scene(drawing([PICTURE], { files: { photo: { ...HELD_IMAGE, mimeType: "image/svg+xml", dataURL: PNG_URL.replace("image/png", "image/svg+xml") } } }))
  expect(shown.files).toEqual({ photo: HELD_IMAGE })
  expect(omitted).toEqual([])
  expect(readOnly).toEqual([])
})

test.each([
  ["at an address", { ...HELD_IMAGE, dataURL: "https://example.com/photo.png" }, "elsewhere"],
  ["without an address", { id: "photo", mimeType: "image/png" }, "elsewhere"],
  ["that is no object", "photo", "elsewhere"],
  ["as SVG", { ...HELD_IMAGE, dataURL: "data:image/svg+xml;base64,PHN2Zy8+" }, "unread"],
  ["of bytes that are no image", { ...HELD_IMAGE, dataURL: "data:image/png;base64,AAAAAAAAAAAAAAAA" }, "unread"]
] as const)("an image the file holds %s shows as an empty box, said so, and never reaches the picture", (_, image, kind) => {
  const { scene: shown, omitted, readOnly } = scene(drawing([PICTURE, { ...PICTURE, id: "again" }], { files: { photo: image } }))
  expect(shown.files).toEqual({})
  expect(omitted).toEqual([leftOutText(kind, 2)])
  expect(readOnly).toEqual([leftOutText(kind, 2)])
})

test("a deleted image needs no file", () => {
  expect(scene(drawing([BOX, { ...PICTURE, isDeleted: true }])).omitted).toEqual([])
})

test("web embeds show as empty boxes without the data an editor would render, and AI frames stay read-only", () => {
  const embeds = [
    { ...BOX, id: "page", type: "iframe", customData: GENERATED_PAGE },
    { ...BOX, id: "site", type: "embeddable", link: "https://example.com", customData: GENERATED_PAGE },
    { ...BOX, id: "ai", type: "magicframe", customData: GENERATED_PAGE },
    { ...BOX, id: "gone", type: "iframe", isDeleted: true, customData: GENERATED_PAGE },
    { ...BOX, customData: { note: "kept" } }
  ]
  const { scene: shown, omitted, readOnly } = scene(drawing(embeds))
  expect(omitted).toEqual([leftOutText("embeds", 2)])
  expect(readOnly).toEqual([AI_FRAMES, leftOutText("embeds", 2)])
  expect(JSON.stringify(shown.elements)).not.toContain("generationData")
  expect(shown.elements.at(-1)).toMatchObject({ customData: { note: "kept" } })
})

test("a drawing without settings draws on white, and one with a canvas colour draws on it", () => {
  expect(scene(JSON.stringify({ type: "excalidraw", elements: [BOX] })).scene).toMatchObject({ background: "#ffffff", files: {} })
  expect(scene(drawing([BOX], { appState: { viewBackgroundColor: "#fdf6e3" } })).scene.background).toBe("#fdf6e3")
})
