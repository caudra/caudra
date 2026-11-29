import { expect, test } from "bun:test"
import { readFileSync } from "node:fs"

import { DRAWING_LIMITS } from "./limits"
import {
  BYTE_ORDER,
  CROP,
  CROWDED,
  drawnImages,
  ELBOW_ROUTE,
  fileBytesOf,
  FONT_SIZE,
  IMAGE_SCALE,
  LABEL_ANGLE,
  LEGACY_FONT,
  leftOutText,
  LINE_HEIGHT,
  LONE_SURROGATE,
  LONG_INDEX,
  LONG_NAME,
  LONG_TEXT,
  MARK_STACK,
  NO_POINTS,
  NO_SIZE,
  NON_IMAGE_SCALE,
  NOT_DRAWING,
  NUMBER_RANGE,
  omissions,
  openDrawing,
  OTHER_BINDINGS,
  OTHER_FILL,
  ONE_SIDED_LABEL,
  OTHER_STROKE,
  OUT_OF_BOUNDS,
  RAW_VALUE,
  readOnlyReasons,
  ROUGHNESS,
  SHARED_LABEL,
  STICKY_COLOUR,
  STROKE_WIDTH,
  TOO_COMPLEX,
  TOO_DEEP,
  TOO_LARGE,
  TOO_LONG,
  TOO_MANY_ELEMENTS,
  TOO_MANY_POINTS,
  TWO_LABELS,
  UNACCEPTED,
  UNADDRESSED,
  UNDRAWN_LABEL,
  UNKNOWN_TYPES,
  type ImageFile,
  type LeftOut,
  type OpenedDrawing
} from "./scene"
import { drawingWork, type FileBytes } from "./work"

/** A combining acute accent. */
const ACUTE = "\u0301"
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
  depth: TOO_DEEP,
  loneSurrogate: LONE_SURROGATE,
  numberRange: NUMBER_RANGE,
  rawValueKey: RAW_VALUE,
  notDrawing: NOT_DRAWING,
  elements: TOO_MANY_ELEMENTS,
  unknownType: UNKNOWN_TYPES,
  coordinate: OUT_OF_BOUNDS,
  linearSpan: TOO_LONG,
  points: TOO_MANY_POINTS,
  strokeWidth: STROKE_WIDTH,
  roughness: ROUGHNESS,
  fillStyle: OTHER_FILL,
  strokeStyle: OTHER_STROKE,
  textBytes: LONG_TEXT,
  frameName: LONG_NAME,
  index: LONG_INDEX,
  bindings: CROWDED,
  legacyFont: LEGACY_FONT,
  lineHeight: LINE_HEIGHT,
  noSize: NO_SIZE,
  markStack: MARK_STACK,
  twoLabels: TWO_LABELS,
  sharedLabel: SHARED_LABEL,
  oneSidedLabel: ONE_SIDED_LABEL,
  labelAngle: LABEL_ANGLE,
  stickyColour: STICKY_COLOUR,
  elbowRoute: ELBOW_ROUTE,
  imageScale: IMAGE_SCALE,
  nonImageScale: NON_IMAGE_SCALE,
  fieldType: UNACCEPTED,
  noPoints: NO_POINTS,
  fontSize: FONT_SIZE,
  crop: CROP,
  undrawnLabel: UNDRAWN_LABEL,
  work: TOO_COMPLEX
}
const OPENS = "opens"
/** The start of the names of the cases that pin where the estimate stops once its total passes the bound. */
const STOPPED = "estimate_stopped_"
const NO_FILE: FileBytes = { tokens: 0, whitespace: 0 }
/** The characters JSON reads as whitespace between its tokens. */
const JSON_WHITESPACE = new Set([" ", "\t", "\n", "\r"])
const BOX = { id: "box", type: "rectangle", x: 0, y: 0, width: 100, height: 60 }
const LABEL = { id: "label", type: "text", x: 10, y: 10, width: 80, height: 25, text: "hi", containerId: "box" }
const PICTURE = { ...BOX, id: "picture", type: "image", fileId: "photo" }
const ARROW = { ...BOX, id: "arrow", type: "arrow", points: [[0, 0], [1, 1]] }
const LINE = { ...ARROW, id: "line", type: "line" }
const STROKE = { ...ARROW, id: "stroke", type: "freedraw" }
/** A whole PNG of 2 by 1 pixels. */
const PNG_URL = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAYAAAD0In+KAAAADklEQVR4nGMwTpv5H4QBESsEY8JFerUAAAAASUVORK5CYII="
const HELD_IMAGE: ImageFile = { id: "photo", mimeType: "image/png", dataURL: PNG_URL }
const GENERATED_PAGE = { generationData: { status: "done", html: "<p>hi</p>" } }
const PROTOTYPE_NAMES = ["__proto__", "constructor", "toString"]
/** The levels a drawing nests an element's fields in: the file, its elements, and the element. */
const FIELD_DEPTH = 3
/** A GIF of a 1 by 1 screen whose one frame is 4,000 by 4,001 pixels. */
const GIF_FRAME_PAST_SCREEN = Buffer.from([...Buffer.from("GIF89a"), 1, 0, 1, 0, 0, 0, 0, 0x2c, 0, 0, 0, 0, 0xa0, 0x0f, 0xa1, 0x0f, 0, 2, 1, 0, 0, 0x3b])
/** A PNG of 1 by 1 pixels with an APNG frame of 4,001 by 4,000 pixels after its header. */
const APNG_FRAME_PAST_CANVAS = (() => {
  const png = Buffer.from(pngURL(1, 1).slice(PNG_URL.indexOf(",") + 1), "base64")
  const frame = [...big32(26), ...Buffer.from("fcTL"), ...big32(0), ...big32(4_001), ...big32(4_000), ...big32(0), ...big32(0), 0, 1, 0, 1, 0, 0, 0, 0, 0, 0]
  return Buffer.concat([png.subarray(0, 33), Buffer.from(frame), png.subarray(33)])
})()

interface LimitCase {
  name: string
  elements?: unknown
  text?: string
  files?: object
  prefix?: string
  bytes?: number
  indent?: string
  expect: string
  omitted?: Partial<Record<LeftOut, number>>
  total?: number
}

function drawing(elements: unknown[], fields: Record<string, unknown> = {}, indent?: string): string {
  return JSON.stringify({ type: "excalidraw", version: 2, source: "test", elements, appState: {}, files: {}, ...fields }, null, indent)
}

/** How many characters of the JSON `text` outside strings are whitespace. */
function whitespaceOutsideStrings(text: string): number {
  let count = 0
  let inString = false
  for (let index = 0; index < text.length; index++) {
    const character = text[index]
    if (inString) {
      if (character === "\\") index++
      else if (character === '"') inString = false
    } else if (character === '"') inString = true
    else if (JSON_WHITESPACE.has(character)) count++
  }
  return count
}

const sizeOf = (text: string) => new TextEncoder().encode(text).length

function opened(text: string): OpenedDrawing {
  return openDrawing(text, sizeOf(text))
}

function scene(text: string) {
  const result = opened(text)
  if ("refused" in result) throw new Error(result.refused)
  return result
}

/** `value` with each `{ repeat, times }` in it replaced by `times` copies of `repeat` joined: a text
 * repeated, or the items of a list repeated in order, spliced into the list that holds them. Each
 * copy is a value of its own, as parsing the file gives it, since the estimate prices each element
 * object it draws. Each `{ nest }` becomes that many lists, each holding the next. */
function expanded(value: unknown): unknown {
  if (Array.isArray(value)) return value.flatMap((item) => (repeat(item) && Array.isArray(item.repeat) ? (expanded(item) as unknown[]) : [expanded(item)]))
  if (typeof value !== "object" || value === null) return value
  if ("nest" in value && typeof value.nest === "number") return Array.from({ length: value.nest - 1 }).reduce<unknown[]>((inner) => [inner], [])
  if (repeat(value)) {
    if (typeof value.repeat === "string") return value.repeat.repeat(value.times)
    return Array.from({ length: value.times }, () => expanded(value.repeat)).flat()
  }
  return Object.fromEntries(Object.entries(value).map(([key, field]) => [key, expanded(field)]))
}

function repeat(value: unknown): value is { repeat: unknown; times: number } {
  return typeof value === "object" && value !== null && "repeat" in value && "times" in value && typeof value.times === "number"
}

/** A PNG whose chunks run whole, declaring `width` by `height` pixels, with `data` bytes of image
 * data that the gate never inflates. */
function pngURL(width: number, height: number, data = 1): string {
  const chunk = (type: string, body: number[]) => [...big32(body.length), ...[...type].map((character) => character.charCodeAt(0)), ...body, 0, 0, 0, 0]
  const header = chunk("IHDR", [...big32(width), ...big32(height), 8, 6, 0, 0, 0])
  const bytes = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, ...header, ...big32(data), 0x49, 0x44, 0x41, 0x54]
  return `data:image/png;base64,${Buffer.concat([Buffer.from(bytes), Buffer.alloc(data + 4), Buffer.from(chunk("IEND", []))]).toString("base64")}`
}

function big32(value: number): number[] {
  return [value >>> 24, (value >>> 16) & 0xff, (value >>> 8) & 0xff, value & 0xff]
}

test("a drawing excalidraw.com saves opens whole and writable, sticky note and bindings included", () => {
  const { scene: shown, readOnly, leftOut } = scene(EXCALIDRAW_COM)
  expect(readOnly).toEqual([])
  expect(omissions(leftOut)).toEqual([])
  expect(shown.elements.map((element) => element.type)).toEqual(["rectangle", "text", "stickynote", "text", "arrow"])
  expect(shown.background).toBe("#ffffff")
})

test.each(LIMIT_CASES.map((limitCase) => [limitCase.name, limitCase] as const))("%s gives what the drawing module expects", (_, limitCase) => {
  const elements = expanded(limitCase.elements ?? []) as Record<string, unknown>[]
  const files = expanded(limitCase.files ?? {}) as Record<string, unknown>
  const text = limitCase.text ?? `${limitCase.prefix ?? ""}${drawing(elements, { files }, limitCase.indent)}`
  const padded = limitCase.bytes === undefined ? text : text + " ".repeat(limitCase.bytes - sizeOf(text))
  const result = opened(padded)
  if (limitCase.total !== undefined) {
    const images = drawnImages(elements, files)
    const drawn = "images" in images ? images : { images: new Map(), unshown: new Set<string>() }
    const file = fileBytesOf(sizeOf(padded), whitespaceOutsideStrings(padded), files, drawn.unshown)
    expect(drawingWork(elements, drawn.images, file, DRAWING_LIMITS.pixels).total).toBe(limitCase.total)
  }
  if (limitCase.expect !== OPENS) {
    if (!("refused" in result)) throw new Error("the file opened")
    expect(result.refused).toContain(REFUSALS[limitCase.expect])
    return
  }
  if ("refused" in result) throw new Error(result.refused)
  const omitted = Object.entries(limitCase.omitted ?? {}).map(([kind, count]) => leftOutText(kind as LeftOut, count))
  expect(omissions(result.leftOut)).toEqual(omitted)
  expect(readOnlyReasons(result)).toEqual(expect.arrayContaining(omitted))
})

test("the shared limit cases refuse past every limit the gate refuses for", () => {
  const refused = new Set(LIMIT_CASES.map((limitCase) => limitCase.expect))
  expect(Object.keys(REFUSALS).filter((reason) => !refused.has(reason))).toEqual([])
  expect(Object.keys(REFUSALS).filter((reason) => !(reason in DRAWING_LIMITS))).toEqual([
    "byteOrderMark",
    "loneSurrogate",
    "numberRange",
    "rawValueKey",
    "notDrawing",
    "unknownType",
    "fillStyle",
    "strokeStyle",
    "legacyFont",
    "noSize",
    "twoLabels",
    "sharedLabel",
    "oneSidedLabel",
    "labelAngle",
    "stickyColour",
    "elbowRoute",
    "imageScale",
    "nonImageScale",
    "fieldType",
    "noPoints",
    "fontSize",
    "crop",
    "undrawnLabel"
  ])
})

test("the work threshold's neighbours price either side of it, a pair for each cost, and the cases where the estimate stops are past it", () => {
  const priced = LIMIT_CASES.filter((limitCase) => limitCase.total !== undefined)
  const neighbours = priced.filter(({ name }) => !name.startsWith(STOPPED))
  for (const { name, total, expect: verdict } of priced) expect({ name, within: (total ?? 0) <= DRAWING_LIMITS.work }).toEqual({ name, within: verdict === OPENS })
  expect(neighbours.filter(({ expect: verdict }) => verdict === OPENS)).toHaveLength(neighbours.length / 2)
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

test("brackets inside strings count toward no depth, past an escaped quote or a closing backslash", () => {
  const atLimit = expanded({ nest: DRAWING_LIMITS.depth - FIELD_DEPTH })
  expect(opened(drawing([{ ...BOX, link: `"${"[{".repeat(DRAWING_LIMITS.depth)}` }, { ...BOX, id: "end", link: "a\\", customData: atLimit }]))).not.toHaveProperty("refused")
  expect(opened(drawing([{ ...BOX, link: "a\\", customData: [atLimit] }]))).toEqual({ refused: TOO_DEEP })
})

test("element types the pinned editor drops keep the whole drawing from drawing, a few named in the order the file holds them", () => {
  const kinds = ["widget", "gizmo", "z".repeat(300), "b", "c", "a", "widget"]
  const result = opened(drawing([BOX, ...kinds.map((type, index) => ({ ...BOX, id: `${index}`, type })), { ...BOX, id: "n", type: 1 }]))
  expect(result).toEqual({ refused: `${UNKNOWN_TYPES}: "widget", "gizmo", "${"z".repeat(200)}…", "b", "c", and 2 more` })
})

test("a refusal names the element by its id, cut short", () => {
  expect(opened(drawing([{ ...BOX, id: "x".repeat(300), strokeWidth: -1 }]))).toEqual({ refused: `element "${"x".repeat(200)}…" ${STROKE_WIDTH}` })
  expect(opened(drawing([{ ...BOX, id: 7, roughness: 11 }]))).toEqual({ refused: `element without an id ${ROUGHNESS}` })
})

test.each([["constructor"], ["__proto__"], ["dashdot"], [1], [["dashed"]]])("a stroke style the pinned version does not draw, such as %p, keeps the drawing from opening", (strokeStyle) => {
  expect(opened(drawing([{ ...BOX, strokeStyle }, { ...BOX, id: "big", width: 40_000, height: 40_000, fillStyle: "hachure", backgroundColor: "#000" }]))).toEqual({
    refused: `element "box" ${OTHER_STROKE}`
  })
})

test.each([
  ["isDeleted", BOX, "yes"],
  ["strokeColor", BOX, { r: 0 }],
  ["groupIds", BOX, [1]],
  ["frameId", BOX, 1],
  ["roundness", BOX, { type: "constructor" }],
  ["roundness", BOX, "round"],
  ["boundElements", BOX, "text"],
  ["boundElements", BOX, [{ id: 1, type: "text" }]],
  ["boundElements", BOX, [{ id: "a", type: "rectangle" }]],
  ["boundElementIds", BOX, [{}]],
  ["font", LABEL, null],
  ["fontFamily", LABEL, "Virgil"],
  ["lineHeight", LABEL, "1.25"],
  ["containerId", LABEL, 5],
  ["fileId", PICTURE, 5],
  ["crop", PICTURE, { x: 0, y: 0, width: "2", height: 1 }],
  ["elbowed", ARROW, "yes"],
  ["startBinding", ARROW, { elementId: 7 }],
  ["endBinding", ARROW, { elementId: "box", mode: "orbit", fixedPoint: [0.5] }],
  ["startBinding", ARROW, { elementId: "box", mode: "outside" }],
  ["pressures", STROKE, [0.5, 2]],
  ["strokeOptions", STROKE, { streamline: -1 }],
  ["index", BOX, 5],
  ["opacity", BOX, []],
  ["opacity", BOX, 101],
  ["opacity", BOX, -1],
  ["seed", BOX, 2 ** 31],
  ["seed", BOX, 0.5],
  ["seed", BOX, -1],
  ["textAlign", LABEL, "justify"],
  ["verticalAlign", LABEL, "baseline"],
  ["autoResize", LABEL, "no"],
  ["startArrowhead", ARROW, "star"],
  ["endArrowhead", ARROW, ""],
  ["endArrowhead", LINE, "star"],
  ["polygon", LINE, "yes"],
  ["fixedSegments", ARROW, [{ index: 1, start: [0, 0] }]],
  ["fixedSegments", ARROW, [{ index: 2, start: [0, 0], end: [1, 1] }]],
  ["fixedSegments", ARROW, [{ index: 0, start: [0, 0], end: [1, 1] }]],
  ["fixedSegments", { ...ARROW, points: [[0, 0], [1, 0], [1, 1]] }, [{ index: 1.5, start: [0, 0], end: [1, 1] }]],
  ["startIsSpecial", ARROW, "yes"],
  ["endIsSpecial", ARROW, 1],
  ["simulatePressure", STROKE, "yes"],
  ["version", BOX, "2"],
  ["version", BOX, -1],
  ["version", BOX, 1.5],
  ["version", BOX, 2 ** 53],
  ["versionNonce", BOX, "1"],
  ["versionNonce", BOX, 0.5],
  ["updated", BOX, -1],
  ["updated", BOX, "2026-11-27"],
  ["locked", BOX, "yes"],
  ["status", PICTURE, "loaded"]
])("an element whose %s holds a value of another type keeps the drawing from opening", (key, element, value) => {
  expect(opened(drawing([{ ...element, [key]: value }]))).toEqual({ refused: `element "${element.id}" has its ${key} ${UNACCEPTED}` })
})

test.each([
  ["version", BOX, 2 ** 53 - 1],
  ["version", BOX, 0],
  ["versionNonce", BOX, -(2 ** 53 - 1)],
  ["versionNonce", BOX, null],
  ["updated", BOX, 0],
  ["updated", BOX, null],
  ["locked", BOX, true],
  ["status", PICTURE, "error"],
  ["status", PICTURE, ""],
  ["boundElements", BOX, [{ id: "a", type: "arrow" }, { id: "t", type: "text" }]],
  ["startBinding", ARROW, { elementId: "box", mode: "skip" }],
  ["startBinding", ARROW, { elementId: "box", mode: "" }],
  ["fixedSegments", ARROW, [{ index: 1, start: [0, 0], end: [1, 1] }]],
  ["fixedSegments", { ...ARROW, points: [[0, 0], [1, 0], [1, 1], [2, 1]] }, [{ index: 3, start: [1, 1], end: [2, 1] }]],
])("an element whose %s holds a value at the edge of its type opens", (key, element, value) => {
  expect(opened(drawing([BOX, { ...element, id: "edge", [key]: value }]))).not.toHaveProperty("refused")
})

test("an index over the limit keeps the drawing from opening, even one too long for restore to make keys beside, and one at the limit opens", () => {
  expect(opened(drawing([{ ...BOX, index: "V".repeat(DRAWING_LIMITS.index) }]))).not.toHaveProperty("refused")
  for (const length of [DRAWING_LIMITS.index + 1, 2_000_000]) expect(opened(drawing([{ ...BOX, index: "z".repeat(length) }, { ...BOX, id: "next" }]))).toEqual({ refused: `element "box" ${LONG_INDEX}` })
})

test("a deleted element keeps to the bounds of a drawn one, as an editor restores it too", () => {
  expect(opened(drawing([BOX, { ...BOX, id: "gone", x: 1e9, isDeleted: true }]))).toEqual({ refused: `element "gone" ${OUT_OF_BOUNDS}` })
  expect(opened(drawing([BOX, { ...BOX, id: "gone", type: "line", isDeleted: true }]))).toEqual({ refused: `element "gone" ${NO_POINTS}` })
})

test.each([
  ["a legacy font that does not start with its size", { font: "Virgil 20px" }, LEGACY_FONT],
  ["a legacy font of no size", { font: "0px Virgil" }, FONT_SIZE],
  ["a font size of zero", { fontSize: 0 }, FONT_SIZE],
  ["a line height past the most", { lineHeight: DRAWING_LIMITS.lineHeight + 0.5 }, LINE_HEIGHT],
  ["a line height below the least", { lineHeight: 1e-9 }, LINE_HEIGHT],
  ["a height that gives a line height past the most", { height: 20 * DRAWING_LIMITS.lineHeight + 1, fontSize: 20 }, LINE_HEIGHT],
  ["no size", { width: 0, height: 0 }, NO_SIZE],
  ["five combining marks on one letter", { text: `a${ACUTE.repeat(5)}` }, MARK_STACK],
  ["five enclosing marks on one letter", { text: `a${"\u20dd".repeat(5)}` }, MARK_STACK],
  ["three marks on a letter that decomposes into two more", { text: `Ǻ${ACUTE.repeat(3)}` }, MARK_STACK],
  ["five marks with a zero-width non-joiner among them", { text: `a${ACUTE.repeat(2)}\u200c${ACUTE.repeat(3)}` }, MARK_STACK],
  ["five marks in the text it wraps again from", { originalText: `a${ACUTE.repeat(5)}` }, MARK_STACK],
])("a text with %s keeps the drawing from opening", (_, fields, reason) => {
  expect(opened(drawing([{ ...LABEL, containerId: null, ...fields }]))).toEqual({ refused: `element "label" ${reason}` })
})

test.each([
  ["four combining marks on one letter", `a${ACUTE.repeat(4)}`],
  ["three marks, a letter, and three more", `a${ACUTE.repeat(3)}b${ACUTE.repeat(3)}`],
  ["Vietnamese, decomposed", "Tiếng Việt có dấu: Ẫ ệ ữ ợ ằ".normalize("NFD")],
  ["Hebrew with its points and cantillation", "בְּרֵאשִׁ֖ית בָּרָ֣א אֱלֹהִ֑ים"],
  ["Arabic with the marks of the Quran", "بِسْمِ ٱللَّهِ ٱلرَّحْمَٰنِ ٱلرَّحِيمِ"],
  ["Thai with its vowels and tones", "ที่นี่ น้ำ กิ์ ปั๋ฟุ้"],
  ["Devanagari with Vedic accents", "अग्निमी॑ळे पु॒रोहि॑तं क्ष्म्य"],
  ["Tibetan stacks", "བསྒྲུབས ཧཱུྃ ཀྵྻ ཨོཾ"],
])("a text with %s opens", (_, text) => {
  expect(opened(drawing([{ ...LABEL, containerId: null, text, originalText: text }]))).not.toHaveProperty("refused")
})

test("a deleted text stacks as many marks as it likes, as nothing draws it", () => {
  expect(opened(drawing([BOX, { ...LABEL, containerId: null, isDeleted: true, text: `a${ACUTE.repeat(50)}` }]))).not.toHaveProperty("refused")
})

test.each([
  ["a frame's name", { type: "frame", name: `Plan Z${ACUTE.repeat(5)}` }],
  ["an AI frame's name", { type: "magicframe", name: `Plan Z${ACUTE.repeat(5)}` }],
  ["the link an embed's box writes out", { type: "embeddable", link: `https://example.com/a${ACUTE.repeat(5)}` }],
  ["an embed's link, written as character references restore decodes", { type: "embeddable", link: `https://example.com/a${"&#769;".repeat(5)}` }],
  ["an embed's link, written as references String.fromCharCode reads", { type: "embeddable", link: "https://example.com/a&#0x301;&#66305;&#769e0;&#00769&#0o1401;" }],
  ["an embed's link, split by what restore drops", { type: "embeddable", link: `https://example.com/a${ACUTE}\u0001${ACUTE}\u2000${ACUTE}&Tab;${ACUTE}\ufeff${ACUTE}` }],
])("five marks on one letter of %s keep the drawing from opening", (_, fields) => {
  expect(opened(drawing([{ ...BOX, ...fields }]))).toEqual({ refused: `element "box" ${MARK_STACK}` })
})

test.each([
  ["a frame's name of four marks on one letter", { type: "frame", name: `Plan Z${ACUTE.repeat(4)}` }],
  ["a deleted frame's name", { type: "frame", name: `Plan Z${ACUTE.repeat(24)}`, isDeleted: true }],
  ["an iframe's link, which its box never writes out", { type: "iframe", link: `https://example.com/a${ACUTE.repeat(5)}` }],
  ["an embed's link of four marks written as character references", { type: "embeddable", link: `https://example.com/a${"&#769;".repeat(4)}` }],
  ["an embed's link whose marks a referenced letter splits", { type: "embeddable", link: `https://example.com/a${ACUTE.repeat(3)}&#98;${ACUTE.repeat(3)}` }],
  ["an iframe's link of five marks written as character references", { type: "iframe", link: `https://example.com/a${"&#769;".repeat(5)}` }],
  ["a rectangle's link", { link: `https://example.com/a${ACUTE.repeat(5)}` }],
])("%s opens", (_, fields) => {
  expect(opened(drawing([BOX, { ...BOX, id: "other", ...fields }]))).not.toHaveProperty("refused")
})

test("a text's legacy font sets the size it draws at and the family it draws in", () => {
  const big = { ...LABEL, containerId: null, text: "Ж".repeat(50) }
  const work = (fields: object) => drawingWork([{ ...big, ...fields }], new Map(), NO_FILE, DRAWING_LIMITS.pixels).total
  expect(work({ font: "300px Virgil", fontSize: 1, fontFamily: 2 })).toBe(work({ fontSize: 300, fontFamily: 1 }))
  expect(work({ font: "300px Lilita One", fontFamily: 7 })).toBe(work({ fontSize: 300, fontFamily: 5 }))
  expect(work({ fontSize: 300 })).toBeGreaterThan(work({ fontSize: 1 }))
})

test("an empty text of no size, which restore deletes and nothing draws, still opens", () => {
  expect(scene(drawing([BOX, { ...LABEL, containerId: null, text: "", width: 0, height: 0 }])).leftOut.size).toBe(0)
})

test.each([
  ["two texts that name it", [{ ...BOX, boundElements: [{ type: "text", id: "label" }] }, LABEL, { ...LABEL, id: "other" }]],
  ["two texts it lists", [{ ...BOX, boundElements: [{ type: "text", id: "label" }, { type: "text", id: "other" }] }, { ...LABEL, containerId: null }, { ...LABEL, id: "other", containerId: null }]]
])("a container with %s keeps the drawing from opening, as a picture draws only the first", (_, elements) => {
  expect(opened(drawing(elements))).toEqual({ refused: `element "box" ${TWO_LABELS}` })
})

test("a text whose container draws no label keeps the drawing from opening, and one whose container is gone draws on its own", () => {
  expect(opened(drawing([{ ...BOX, boundElements: [{ type: "arrow", id: "label" }] }, LABEL]))).toEqual({ refused: `element "label" ${UNDRAWN_LABEL}` })
  expect(omissions(scene(drawing([{ ...BOX, isDeleted: true }, LABEL, { ...LABEL, id: "other" }])).leftOut)).toEqual([])
  expect(scene(drawing([{ ...BOX, boundElements: [{ type: "text", id: "label" }] }, LABEL])).readOnly).toEqual([])
})

test.each([
  ["an arrow", ARROW],
  ["a box", BOX]
])("a text %s lists first as an arrow, then as its label, keeps the drawing from opening, as the editor keeps the first entry for each id and draws no label", (_, container) => {
  const listed = { ...container, boundElements: [{ type: "arrow", id: "label" }, { type: "text", id: "label" }] }
  expect(opened(drawing([listed, { ...LABEL, containerId: container.id }]))).toEqual({ refused: `element "label" ${UNDRAWN_LABEL}` })
  const labelFirst = { ...container, boundElements: [{ type: "text", id: "label" }, { type: "arrow", id: "label" }] }
  expect(opened(drawing([labelFirst, { ...LABEL, containerId: container.id }]))).not.toHaveProperty("refused")
})

const LISTS_LABEL = { boundElements: [{ type: "text", id: "label" }] }
const NOTE = { ...BOX, id: "note", type: "stickynote", ...LISTS_LABEL }

test.each([
  ["an arrow lists as its label, while it names no container", [{ ...ARROW, ...LISTS_LABEL }, { ...LABEL, containerId: null }]],
  ["a container lists, while it names one that is gone", [{ ...BOX, ...LISTS_LABEL }, { ...LABEL, containerId: "gone" }]],
  ["names as its container, which does not list it", [BOX, LABEL]],
  ["a deleted container lists, while it names none", [{ ...BOX, isDeleted: true, ...LISTS_LABEL }, { ...LABEL, containerId: null }]],
  ["a container lists by its legacy ids, while it names none", [{ ...BOX, boundElementIds: ["label"] }, { ...LABEL, containerId: null }]]
])("a text %s keeps the drawing from opening, as the editor links the two both ways and a picture does not", (_, elements) => {
  expect(opened(drawing(elements))).toEqual({ refused: `element "label" ${ONE_SIDED_LABEL}` })
})

test("a text two containers list keeps the drawing from opening, as the editor binds a label to one", () => {
  expect(opened(drawing([{ ...BOX, ...LISTS_LABEL }, { ...BOX, id: "other", ...LISTS_LABEL }, LABEL]))).toEqual({ refused: `element "label" ${SHARED_LABEL}` })
})

test.each([
  ["a box's label at another angle than the box's", [{ ...BOX, angle: 0.5, ...LISTS_LABEL }, { ...LABEL, angle: 0.4 }]],
  ["an arrow's label turned", [{ ...ARROW, ...LISTS_LABEL }, { ...LABEL, containerId: "arrow", angle: 0.1 }]],
  ["a text turned whose container is gone", [{ ...LABEL, containerId: "gone", angle: 1 }]],
  ["a text at another angle than its deleted container's", [{ ...BOX, isDeleted: true, angle: 1 }, LABEL]]
])("%s keeps the drawing from opening, as the editor turns a label to its container's angle", (_, elements) => {
  expect(opened(drawing(elements))).toEqual({ refused: `element "label" ${LABEL_ANGLE}` })
})

test("a label at its container's angle opens, and so does one on an arrow at none", () => {
  expect(opened(drawing([{ ...BOX, angle: 0.5, ...LISTS_LABEL }, { ...LABEL, angle: 0.5 }]))).not.toHaveProperty("refused")
  expect(opened(drawing([{ ...ARROW, angle: 0.5, ...LISTS_LABEL }, { ...LABEL, containerId: "arrow" }]))).not.toHaveProperty("refused")
})

test.each([
  ["transparent", { strokeColor: "transparent" }, {}],
  ["of another colour than its note", { strokeColor: "#e03131" }, {}],
  ["of a named colour, even its note's", { strokeColor: "red" }, { strokeColor: "red" }]
])("a sticky note's label %s keeps the drawing from opening, as the editor colours the two alike", (_, label, note) => {
  expect(opened(drawing([{ ...NOTE, ...note }, { ...LABEL, containerId: "note", ...label }]))).toEqual({ refused: `element "label" ${STICKY_COLOUR}` })
})

test("a sticky note's label of its note's hex colour opens, and so does one where neither has a colour", () => {
  expect(opened(drawing([{ ...NOTE, strokeColor: "#E03131" }, { ...LABEL, containerId: "note", strokeColor: "#E03131" }]))).not.toHaveProperty("refused")
  expect(opened(drawing([NOTE, { ...LABEL, containerId: "note" }]))).not.toHaveProperty("refused")
})

test.each([
  ["bound to nothing", {}],
  ["bound only to an element that is gone", { startBinding: { elementId: "gone", mode: "orbit", fixedPoint: [0.5, 0.5] } }]
])("an elbow arrow whose points are not at right angles, %s, keeps the drawing from opening, as the editor routes it again", (_, fields) => {
  const arrow = { ...ARROW, elbowed: true, points: [[0, 0], [100, 1]], ...fields }
  expect(opened(drawing([BOX, arrow]))).toEqual({ refused: `element "arrow" ${ELBOW_ROUTE}` })
})

test("an elbow arrow opens with its points at right angles, or with a binding that holds it", () => {
  expect(opened(drawing([BOX, { ...ARROW, elbowed: true, points: [[0, 0], [100, 0.99], [100.99, 100]] }]))).not.toHaveProperty("refused")
  const bound = { ...ARROW, elbowed: true, points: [[0, 0], [100, 100]], endBinding: { elementId: "box", mode: "orbit", fixedPoint: [0.5, 0.5] } }
  expect(opened(drawing([BOX, bound]))).not.toHaveProperty("refused")
})

test("ids named like the fields of every object read as any other id", () => {
  const elements = PROTOTYPE_NAMES.flatMap((id) => [
    { ...BOX, id, boundElements: [{ type: "text", id: `${id}-label` }] },
    { ...LABEL, id: `${id}-label`, containerId: id }
  ])
  expect(scene(drawing(elements)).readOnly).toEqual([])
})

test.each(PROTOTYPE_NAMES)("an image the file does not hold under the id %s shows as an empty box", (fileId) => {
  const { scene: shown, leftOut } = scene(drawing([{ ...PICTURE, fileId }]))
  expect(omissions(leftOut)).toEqual([leftOutText("elsewhere", 1)])
  expect(Object.keys(shown.files)).toEqual([])
  expect(shown.files[fileId]).toBeUndefined()
})

test("an image the file holds under the id __proto__ draws, from a dictionary without a prototype that holds only what the pin reads", () => {
  const files = { ["__proto__"]: { ...HELD_IMAGE, id: "__proto__", created: 1, nested: { dataURL: "/same.png" } } }
  const { scene: shown, leftOut } = scene(drawing([{ ...PICTURE, fileId: "__proto__" }], { files }))
  expect(omissions(leftOut)).toEqual([])
  expect(Object.getPrototypeOf(shown.files)).toBeNull()
  expect(Object.entries(shown.files)).toEqual([["__proto__", { id: "__proto__", mimeType: "image/png", dataURL: PNG_URL }]])
})

test("an image file every element names is read once", () => {
  const url = pngURL(1000, 1000, 1_500_000)
  const elements = Array.from({ length: 4_000 }, (_, index) => ({ ...PICTURE, id: `${index}`, fileId: "__proto__", width: 1, height: 1 }))
  const { leftOut, scene: shown } = scene(drawing(elements, { files: { ["__proto__"]: { ...HELD_IMAGE, dataURL: url } } }))
  expect(omissions(leftOut)).toEqual([])
  expect(shown.images.get("__proto__")).toEqual({ size: expect.objectContaining({ width: 1000, height: 1000 }), elements: 4_000 })
})

test.each([
  ["a GIF whose frame reaches past its screen", `data:image/gif;base64,${GIF_FRAME_PAST_SCREEN.toString("base64")}`],
  ["an APNG whose frame reaches past its canvas", `data:image/png;base64,${APNG_FRAME_PAST_CANVAS.toString("base64")}`]
])("%s is priced at the frame's size", (_, dataURL) => {
  expect(omissions(scene(drawing([PICTURE], { files: { photo: { ...HELD_IMAGE, dataURL } } })).leftOut)).toEqual([leftOutText("large", 1)])
})

test.each([
  ["a scale past flipping", { scale: [2000, 2000] }, IMAGE_SCALE],
  ["a scale that is no pair", { scale: [1] }, IMAGE_SCALE],
  ["a crop past its pixels", { crop: { x: 1, y: 0, width: 2, height: 1 } }, CROP]
])("an image with %s keeps the drawing from opening", (_, fields, reason) => {
  expect(opened(drawing([{ ...PICTURE, ...fields }], { files: { photo: HELD_IMAGE } }))).toEqual({ refused: `element "picture" ${reason}` })
})

test.each([
  ["a box scaled just past 1", BOX, [1, 1 + Number.EPSILON]],
  ["a line flipped", LINE, [-1, 1]],
  ["a text with an empty scale", { ...LABEL, containerId: null }, []],
  ["a frame whose scale is null", { ...BOX, type: "frame" }, null],
  ["a stroke whose scale is an object the editor reads as a pair", STROKE, { 0: 2, 1: 2 }],
  ["a deleted box scaled", { ...BOX, isDeleted: true }, [2, 2]]
])("%s keeps the drawing from opening, as the editor draws any element but an image at its scale and a picture does not", (_, element, scale) => {
  expect(opened(drawing([{ ...element, scale }]))).toEqual({ refused: `element "${element.id}" ${NON_IMAGE_SCALE}` })
})

test("an image flipped and cropped within its pixels draws", () => {
  const text = drawing([{ ...PICTURE, scale: [-1, 1], crop: { x: 1, y: 0, width: 1, height: 1 } }], { files: { photo: HELD_IMAGE } })
  expect(omissions(scene(text).leftOut)).toEqual([])
})

test.each([
  ["a newer format version", drawing([BOX], { version: 3 }), ["it is format version 3, and this build writes only version 2"]],
  ["no format version", drawing([BOX], { version: undefined }), ["it is format version none, and this build writes only version 2"]],
  ["a format version that is text", drawing([BOX], { version: "v".repeat(300) }), [`it is format version "${"v".repeat(200)}…", and this build writes only version 2`]],
  ["a format version that is a list", drawing([BOX], { version: [2] }), ["it is format version a list, and this build writes only version 2"]],
  ["a format version that is an object", drawing([BOX], { version: { major: 2 } }), ["it is format version an object, and this build writes only version 2"]],
  ["0.18.1 bindings", drawing([BOX, { ...BOX, id: "arrow", type: "arrow", points: [[0, 0], [1, 1]], startBinding: { elementId: "box", focus: 0, gap: 1 } }]), [OTHER_BINDINGS]],
  ["an element without an id", drawing([{ ...BOX, id: "" }]), [UNADDRESSED]],
  ["two elements with one id", drawing([BOX, BOX]), [UNADDRESSED]],
  [
    "every problem",
    drawing([BOX, { ...BOX, type: "arrow", points: [[0, 0], [1, 1]], startBinding: { elementId: "box", gap: 1 } }], { version: "2" }),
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
  const { scene: shown, leftOut, readOnly } = scene(drawing([PICTURE], { files: { photo: { ...HELD_IMAGE, mimeType: "image/svg+xml", dataURL: PNG_URL.replace("image/png", "image/svg+xml") } } }))
  expect(Object.entries(shown.files)).toEqual([["photo", HELD_IMAGE]])
  expect(omissions(leftOut)).toEqual([])
  expect(readOnly).toEqual([])
})

test.each([
  ["at an address", { ...HELD_IMAGE, dataURL: "https://example.com/photo.png" }, "elsewhere"],
  ["without an address", { id: "photo", mimeType: "image/png" }, "elsewhere"],
  ["that is no object", "photo", "elsewhere"],
  ["as SVG", { ...HELD_IMAGE, dataURL: "data:image/svg+xml;base64,PHN2Zy8+" }, "unread"],
  ["of bytes that are no image", { ...HELD_IMAGE, dataURL: "data:image/png;base64,AAAAAAAAAAAAAAAA" }, "unread"],
  ["as a PNG header alone", { ...HELD_IMAGE, dataURL: "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAYAAAA=" }, "unread"],
  ["as a PNG cut short", { ...HELD_IMAGE, dataURL: PNG_URL.slice(0, -8) }, "unread"]
] as const)("an image the file holds %s shows as an empty box, said so, and never reaches the picture", (_, image, kind) => {
  const result = scene(drawing([PICTURE, { ...PICTURE, id: "again" }], { files: { photo: image } }))
  expect(Object.keys(result.scene.files)).toEqual([])
  expect(omissions(result.leftOut)).toEqual([leftOutText(kind, 2)])
  expect(readOnlyReasons(result)).toEqual([leftOutText(kind, 2)])
})

test("the file's size prices the data URL of each image the gate reads but does not draw, and leaves out the URLs it draws, never reads, or no element names", () => {
  const unread = "data:image/png;base64,AAAAAAAAAAAAAAAA"
  const large = `data:image/png;base64,${APNG_FRAME_PAST_CANVAS.toString("base64")}`
  const address = "https://example.com/photo.png"
  const files = {
    photo: { ...HELD_IMAGE, dataURL: unread },
    large: { ...HELD_IMAGE, id: "large", dataURL: large },
    far: { ...HELD_IMAGE, id: "far", dataURL: address },
    shown: { ...HELD_IMAGE, id: "shown" },
    unnamed: { ...HELD_IMAGE, id: "unnamed", dataURL: unread },
  }
  const elements = [PICTURE, ...["large", "far", "shown"].map((id) => ({ ...PICTURE, id, fileId: id }))]
  const text = drawing(elements, { files })
  expect(scene(text).scene.file).toEqual({ tokens: sizeOf(text) - whitespaceOutsideStrings(text) - address.length - PNG_URL.length - unread.length, whitespace: whitespaceOutsideStrings(text) })
})

test("a deleted image needs no file", () => {
  expect(scene(drawing([BOX, { ...PICTURE, isDeleted: true }])).leftOut.size).toBe(0)
})

test("web embeds show as empty boxes without the data an editor would render, AI frames as plain frames, and each is counted", () => {
  const embeds = [
    { ...BOX, id: "page", type: "iframe", customData: GENERATED_PAGE },
    { ...BOX, id: "site", type: "embeddable", link: "https://example.com", customData: GENERATED_PAGE },
    { ...BOX, id: "ai", type: "magicframe", customData: GENERATED_PAGE },
    { ...BOX, id: "gone", type: "iframe", isDeleted: true, customData: GENERATED_PAGE },
    { ...BOX, customData: { note: "kept" } }
  ]
  const result = scene(drawing(embeds))
  expect(omissions(result.leftOut)).toEqual([leftOutText("embeds", 2), leftOutText("aiFrames", 1)])
  expect(readOnlyReasons(result)).toEqual([leftOutText("embeds", 2), leftOutText("aiFrames", 1)])
  expect(JSON.stringify(result.scene.elements)).not.toContain("generationData")
  expect(result.scene.elements.map(({ id }) => id)).toEqual(["page", "site", "ai", "box"])
  expect(result.scene.elements.at(-1)).toMatchObject({ customData: { note: "kept" } })
})

test("a drawing without settings draws on white, and one with a canvas colour draws on it", () => {
  expect(scene(JSON.stringify({ type: "excalidraw", elements: [BOX] })).scene.background).toBe("#ffffff")
  expect(scene(drawing([BOX], { appState: { viewBackgroundColor: "#fdf6e3" } })).scene.background).toBe("#fdf6e3")
})
