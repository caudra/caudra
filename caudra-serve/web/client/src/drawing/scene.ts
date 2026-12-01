import { imageSize, type ImageSize, type ImageType } from "./image-size"
import { DRAWING_LIMITS } from "./limits"
import {
  boundIds,
  containerIdOf,
  drawCounts,
  drawn,
  editorLabel,
  firstLabelId,
  fontSizeOf,
  isFields,
  kindOf,
  labelIds,
  legacyFontSize,
  lineHeightOf,
  numberOf,
  pointsOf,
  rightAngled,
  strokeColorOf,
  textOf,
  type Fields,
} from "./restore"
import { drawingWork, type FileBytes, type Frame } from "./work"

/** The file format version the pinned Excalidraw reads and writes. */
const FORMAT_VERSION = 2
const FILE_TYPE = "excalidraw"
const DEFAULT_BACKGROUND = "#ffffff"
/** The largest grid size and step the pinned editor's settings offer. */
const MAX_GRID = 100
/** The element types the pinned version restores. It drops any other type on open. */
const KNOWN_TYPES: ReadonlySet<string> = new Set([
  "rectangle", "diamond", "ellipse", "text", "arrow", "line", "draw", "freedraw", "image", "frame", "magicframe",
  "iframe", "embeddable", "stickynote",
])
/** The types that show a web page, which a picture draws as an empty box. */
const PAGES: ReadonlySet<string> = new Set(["iframe", "embeddable"])
const AI_FRAME = "magicframe"
const FRAMES: ReadonlySet<string> = new Set(["frame", AI_FRAME])
const PATHS: ReadonlySet<string> = new Set(["line", "draw", "arrow", "freedraw"])
/** The paths whose list of points restore reads before anything else: without one it fails. */
const POINTED: ReadonlySet<string> = new Set(["line", "arrow", "freedraw"])
const LINEAR: ReadonlySet<string> = new Set(["line", "draw", "arrow"])
/** The types restore makes a line of. */
const LINES: ReadonlySet<string> = new Set(["line", "draw"])
/** The fill styles the pinned version draws. rough.js would draw others it was never meant to. */
const FILL_STYLES: ReadonlySet<string> = new Set(["hachure", "cross-hatch", "solid", "zigzag"])
/** The stroke styles the pinned version draws. */
const STROKE_STYLES: ReadonlySet<string> = new Set(["solid", "dashed", "dotted"])
/** The corner roundings the pinned version draws: legacy, proportional, and adaptive. */
const ROUNDNESS_TYPES: ReadonlySet<unknown> = new Set([1, 2, 3])
/** The only scales the pinned version gives an image's sides: as is, or flipped. */
const FLIPS: ReadonlySet<unknown> = new Set([1, -1])
/** The editor draws any other element at the scale it holds, and a picture draws it as is, so the two
 * agree only when each side's scale is 1. */
const UNSCALED: ReadonlySet<unknown> = new Set([1])
const TEXT_ALIGNS: ReadonlySet<unknown> = new Set(["left", "center", "right"])
const VERTICAL_ALIGNS: ReadonlySet<unknown> = new Set(["top", "middle", "bottom"])
/** The arrowheads the pinned version draws, and the older names its restore renames to them. It
 * draws a plain arrowhead for any other name. */
const ARROWHEADS: ReadonlySet<unknown> = new Set([
  "arrow", "bar", "circle", "circle_outline", "triangle", "triangle_outline", "diamond", "diamond_outline",
  "cardinality_one", "cardinality_many", "cardinality_one_or_many", "cardinality_exactly_one", "cardinality_zero_or_many",
  "cardinality_zero_or_one", "dot", "crowfoot_one", "crowfoot_many", "crowfoot_one_or_many",
])
/** The largest seed the pinned version makes. rough.js and the sticky note outline read larger ones
 * modulo 2^32. */
const MAX_SEED = 2 ** 31 - 1
/** The modes of an arrow's binding the pinned version reads. Restore works one out for a binding of no mode. */
const BIND_MODES: ReadonlySet<unknown> = new Set(["inside", "orbit", "skip"])
/** The kinds of element an entry of `boundElements` names. */
const BOUND_TYPES: ReadonlySet<unknown> = new Set(["arrow", "text"])
/** The states of an image file the pinned version reads, which pick the placeholder it draws while the file loads. */
const IMAGE_STATUSES: ReadonlySet<unknown> = new Set(["pending", "saved", "error"])
const MAX_OPACITY = 100
const GEOMETRY = ["x", "y", "width", "height", "angle", "fontSize", "baseHeight", "maxHeight"]
const CROP_FIELDS = ["x", "y", "width", "height"]
const TEXTS = ["text", "originalText", "link"]
/** The fields whose strings each type draws as text: a text's, as it is or wrapped again, a frame's
 * name, and the link an embed's box writes out. */
const DRAWN_TEXTS: ReadonlyMap<string, readonly string[]> = new Map([
  ["text", ["text", "originalText"]],
  ["frame", ["name"]],
  ["magicframe", ["name"]],
  ["embeddable", ["link"]],
])
/** What restore's `normalizeLink` removes from a link, through sanitize-url 6.0.2, before an embed's
 * box writes it out: it decodes each character reference to the UTF-16 code unit
 * `String.fromCharCode` gives it, then drops `&newline;` and `&tab;`, then control and spacing
 * characters. */
const CHARACTER_REFERENCE = /&#(\w+);?/g
const CONTROL_ENTITY = /&(newline|tab);/gi
const CONTROL_CHARACTER = /[\u0000-\u001F\u007F-\u009F\u2000-\u200D\uFEFF]/g
/** More combining marks in a row than `markStack`, with format characters between them. */
const MARK_STACK_RUN = new RegExp(`(?:[\\p{Mn}\\p{Me}]\\p{Cf}*){${DRAWING_LIMITS.markStack + 1}}`, "u")
const BINDING_LISTS = ["boundElements", "boundElementIds"]
const BINDINGS = ["startBinding", "endBinding"]
/** Binding fields of the schema 0.18.1 and older write, which the pinned version rewrites. */
const OTHER_BINDING_FIELDS = ["focus", "gap"]
const IMAGE = "image"
const TEXT = "text"
const EMBEDDABLE = "embeddable"
const ARROW = "arrow"
const FREEDRAW = "freedraw"
const STICKY_NOTE = "stickynote"
/** A colour the pinned version reads as opaque whatever else it reads: `#` and 3 or 6 hex digits. */
const OPAQUE_HEX = /^#(?:[0-9a-f]{3}|[0-9a-f]{6})$/i
const BYTE_ORDER_MARK = 0xfeff
const QUOTE = 0x22
const BACKSLASH = 0x5c
const DOLLAR = 0x24
const OPEN_LIST = 0x5b
const CLOSE_LIST = 0x5d
const OPEN_OBJECT = 0x7b
const CLOSE_OBJECT = 0x7d
const COMMA = 0x2c
const COLON = 0x3a
const SPACE = 0x20
const TAB = 0x09
const LINE_FEED = 0x0a
const CARRIAGE_RETURN = 0x0d
const LOWER_E = 0x65
const UPPER_E = 0x45
const ZERO = 0x30
const NINE = 0x39
const ASCII = 0x80
/** What a character outside strings does to the scan before parsing, by its code. */
const SCALAR = 0
const STRING = 1
const OPENS = 2
const CLOSES = 3
const SEPARATES = 4
const EXPONENT = 5
const ENDS_KEY = 6
const WHITESPACE = 7
const ROLES = characterRoles()
/** An escape of either half of a UTF-16 surrogate pair, trying a high half followed at once by a low
 * half first. */
const SURROGATE_ESCAPES = /\\u[dD][89abAB][0-9a-fA-F]{2}\\u[dD][c-fC-F][0-9a-fA-F]{2}|\\u[dD][89a-fA-F][0-9a-fA-F]{2}/g
const ESCAPE_LENGTH = 6
/** The key `serde_json` reads, with its `raw_value` feature on, as raw JSON in place of the object
 * whose first key it is. The workspace turns that feature on. */
const RAW_VALUE_KEY = "$serde_json::private::RawValue"
/** The longest JSON string that spells `RAW_VALUE_KEY`: each character a `\u` escape. */
const LONGEST_RAW_VALUE_SPELLING = RAW_VALUE_KEY.length * ESCAPE_LENGTH
/** A number of at most this many characters and no exponent is below 10^308, within binary64. */
const LONGEST_FINITE = 308
/** The unknown element types a reason names before it counts the rest. */
const MAX_NAMED_TYPES = 5
/** The characters of the file's own text a reason quotes before it cuts the rest. */
const MAX_QUOTED_CHARS = 200
const ELLIPSIS = "…"
const NO_VERSION = "none"
const MEGAPIXEL = 1_000_000
const DATA_URL = "data:"
const BASE64_MARK = ";base64,"
const encoder = new TextEncoder()
const counted = (count: number) => count.toLocaleString("en-US")

export const TOO_LARGE = `it is over the ${DRAWING_LIMITS.bytes / 1024 / 1024} MiB limit for drawings`
export const BYTE_ORDER = "it starts with a byte order mark, which the drawing module does not read"
export const TOO_DEEP = `it nests lists and objects over ${DRAWING_LIMITS.depth} levels deep, which the drawing module does not read`
export const LONE_SURROGATE = "it escapes one half of a surrogate pair without the other, which the drawing module does not read"
export const NUMBER_RANGE = "it holds a number too large for a 64-bit float, which the drawing module does not read"
export const RAW_VALUE = `it has a key named "${RAW_VALUE_KEY}", which the drawing module does not read`
export const NOT_DRAWING = "it is not an Excalidraw drawing"
export const TOO_MANY_ELEMENTS = `it holds over ${counted(DRAWING_LIMITS.elements)} elements`
export const UNKNOWN_TYPES = "it holds element types this build does not know"
export const OUT_OF_BOUNDS = `has a position, size, angle, font size, or point that is not a number within ±${counted(DRAWING_LIMITS.coordinate)}`
export const NO_POINTS = "has no list of points"
export const TOO_LONG = `is over ${counted(DRAWING_LIMITS.linearSpan)} units across, which this Excalidraw version does not draw`
export const STROKE_WIDTH = `has a stroke width outside 0 to ${DRAWING_LIMITS.strokeWidth}`
export const ROUGHNESS = `has a roughness outside 0 to ${DRAWING_LIMITS.roughness}`
export const TOO_MANY_POINTS = `has over ${counted(DRAWING_LIMITS.points)} points`
export const LONG_TEXT = `has a text or link that is not text or is over ${DRAWING_LIMITS.textBytes / 1024} KiB`
export const LONG_NAME = `has a name that is not text or is over ${counted(DRAWING_LIMITS.frameName)} characters`
export const LONG_INDEX = `has an index over ${counted(DRAWING_LIMITS.index)} characters`
export const CROWDED = `has over ${counted(DRAWING_LIMITS.bindings)} elements bound to it`
export const OTHER_FILL = "uses a fill style this Excalidraw version does not draw"
export const OTHER_STROKE = "uses a stroke style this Excalidraw version does not draw"
export const UNACCEPTED = "field set to a value this build does not accept"
export const LEGACY_FONT = "has a legacy font that does not start with its size in pixels"
export const FONT_SIZE = `has a font size of 0 or less, or over ${counted(DRAWING_LIMITS.coordinate)}`
export const LINE_HEIGHT = `has a line height outside ${DRAWING_LIMITS.leastLineHeight} to ${DRAWING_LIMITS.lineHeight}`
export const NO_SIZE = "is a text of no size, which this Excalidraw version leaves out"
export const MARK_STACK = `draws a text that stacks over ${counted(DRAWING_LIMITS.markStack)} combining marks on one letter, which ink past what a picture frames`
export const IMAGE_SCALE = "scales its image other than flipping it, which this build does not draw"
export const NON_IMAGE_SCALE = "is not an image but has a scale other than [1, 1], which the editor applies and a picture does not"
export const CROP = "crops its image to an area outside it"
export const TWO_LABELS = "has more than one text as its label, and a picture draws only the first"
export const UNDRAWN_LABEL = "is a label its container does not draw"
export const SHARED_LABEL = "is the label of more than one element, and the editor binds a label to one"
export const ONE_SIDED_LABEL = "is a label linked to its container one way only, which the editor repairs when it opens the file and a picture does not"
export const LABEL_ANGLE = "is a label at an angle the editor changes when it opens the file, and a picture does not"
export const STICKY_COLOUR = "is a sticky note's label in colours the editor changes when it opens the file, and a picture does not"
export const ELBOW_ROUTE = "is an elbow arrow bound to nothing whose points are not at right angles, which the editor routes again when it opens the file and a picture does not"
export const TOO_COMPLEX = "it is too complex to draw, mostly because of its"
export const UNREADABLE = "it could not be read"
export const OTHER_BINDINGS = "its arrow bindings use the schema of another Excalidraw version"
export const UNADDRESSED = "some of its elements have no id or share one"
/** What a picture draws in place of what it leaves out, one and many, by why. */
export const LEFT_OUT = {
  embeds: ["web embed shows as an empty box", "web embeds show as empty boxes"],
  aiFrames: ["AI frame shows as a plain frame", "AI frames show as plain frames"],
  elsewhere: ["image the file does not hold shows as an empty box", "images the file does not hold show as empty boxes"],
  unread: [
    "image that is not a whole PNG, JPEG, GIF, or WebP file shows as an empty box",
    "images that are not whole PNG, JPEG, GIF, or WebP files show as empty boxes",
  ],
  large: [
    `image over ${DRAWING_LIMITS.imagePixels / MEGAPIXEL} megapixels shows as an empty box`,
    `images over ${DRAWING_LIMITS.imagePixels / MEGAPIXEL} megapixels show as empty boxes`,
  ],
  past: [
    `image beyond the ${DRAWING_LIMITS.drawingImagePixels / MEGAPIXEL} megapixels a drawing's images may hold shows as an empty box`,
    `images beyond the ${DRAWING_LIMITS.drawingImagePixels / MEGAPIXEL} megapixels a drawing's images may hold show as empty boxes`,
  ],
  frameNames: ["frame name shows cut to fit its frame", "frame names show cut to fit their frames"],
} as const

export type LeftOut = keyof typeof LEFT_OUT
/** How many elements a picture draws in place of each kind of what it leaves out, in the order a
 * note names them. */
export type LeftOutCounts = ReadonlyMap<LeftOut, number>
type ImageGap = Extract<LeftOut, "elsewhere" | "unread" | "large" | "past">
type Check = (value: unknown, element: Fields) => boolean

/** An image as the pinned version reads it from a drawing's files: these fields alone. */
export interface ImageFile {
  id: string
  mimeType: ImageType
  dataURL: string
}

/** An image a picture draws: its size and what else its decode costs, and how many elements show it. */
export interface DrawnImage {
  size: ImageSize
  elements: number
}

/** The editor settings a drawing file keeps, besides its canvas colour, each of the type the pinned
 * editor reads. */
export interface DrawingSettings {
  gridSize?: number
  gridStep?: number
  gridModeEnabled?: boolean
  lockedMultiSelections?: Readonly<Record<string, true>>
}

/** A drawing's scene as the package's own restore takes it: the elements a picture may draw, with
 * embeds stripped of the data an editor would render, the canvas colour, the images that draw, the
 * area of the scene the estimate priced its picture for, and the bytes of the file it priced parsing. */
export interface DrawingScene {
  elements: readonly Fields[]
  /** The canvas colour the file sets. */
  background: string
  settings: DrawingSettings
  /** The images a picture draws, by id, in a dictionary without a prototype. */
  files: Readonly<Record<string, ImageFile>>
  images: ReadonlyMap<string, DrawnImage>
  area: Frame
  file: FileBytes
}

/** A drawing file once opened: its scene, why this build must not write it back, and what a picture
 * of it draws in place of what it leaves out, which also keeps it from being written back; or why
 * it does not draw at all. A picture never leaves anything out without saying so. */
export type OpenedDrawing = { scene: DrawingScene; readOnly: string[]; leftOut: LeftOutCounts } | { refused: string }

/** The type each field restore or the renderer reads must hold, for every element or for the types
 * named, given the element that holds it. A missing field always passes. */
const TYPED: readonly [string, Check, ReadonlySet<string>?][] = [
  ["isDeleted", flag],
  ["strokeColor", (value) => !value || typeof value === "string"],
  ["backgroundColor", (value) => !value || typeof value === "string"],
  ["groupIds", (value) => value === null || strings(value)],
  ["frameId", (value) => value === null || typeof value === "string"],
  ["roundness", (value) => !value || (isFields(value) && ROUNDNESS_TYPES.has(value.type) && (value.value == null || inRange(value.value, 0, DRAWING_LIMITS.coordinate)))],
  ["boundElements", (value) => value === null || (Array.isArray(value) && value.every((entry) => isFields(entry) && typeof entry.id === "string" && BOUND_TYPES.has(entry.type)))],
  ["boundElementIds", (value) => !value || strings(value)],
  ["font", (value) => typeof value === "string", new Set([TEXT])],
  ["fontFamily", (value) => value === null || typeof value === "number", new Set([TEXT])],
  ["lineHeight", (value) => !value || typeof value === "number", new Set([TEXT])],
  ["containerId", (value) => value === null || typeof value === "string", new Set([TEXT])],
  ["fileId", (value) => value === null || typeof value === "string", new Set([IMAGE])],
  ["crop", (value) => value === null || (isFields(value) && CROP_FIELDS.every((key) => typeof value[key] === "number")), new Set([IMAGE])],
  ["elbowed", flag, new Set([ARROW])],
  ["startBinding", binding, new Set([ARROW])],
  ["endBinding", binding, new Set([ARROW])],
  ["pressures", (value) => value === null || (Array.isArray(value) && value.every((pressure) => typeof pressure === "number" && pressure >= 0 && pressure <= 1)), new Set([FREEDRAW])],
  ["strokeOptions", (value) => value === null || (isFields(value) && inRange(value.streamline, 0, 1)), new Set([FREEDRAW])],
  ["index", (value) => value === null || typeof value === "string"],
  ["opacity", (value) => inRange(value, 0, MAX_OPACITY)],
  ["seed", (value) => value === null || (Number.isInteger(value) && inRange(value, 0, MAX_SEED))],
  ["textAlign", (value) => !value || TEXT_ALIGNS.has(value), new Set([TEXT])],
  ["verticalAlign", (value) => !value || VERTICAL_ALIGNS.has(value), new Set([TEXT])],
  ["autoResize", flag, new Set([TEXT])],
  ["startArrowhead", (value) => value === null || ARROWHEADS.has(value), LINEAR],
  ["endArrowhead", (value) => value === null || ARROWHEADS.has(value), LINEAR],
  ["polygon", flag, LINES],
  ["fixedSegments", (value, element) => value === null || (Array.isArray(value) && value.every((segment) => fixedSegment(segment, pointsOf(element).length))), new Set([ARROW])],
  ["startIsSpecial", flag, new Set([ARROW])],
  ["endIsSpecial", flag, new Set([ARROW])],
  ["simulatePressure", flag, new Set([FREEDRAW])],
  ["version", (value) => !value || (Number.isSafeInteger(value) && (value as number) > 0)],
  ["versionNonce", (value) => value === null || Number.isSafeInteger(value)],
  ["updated", (value) => value === null || (Number.isSafeInteger(value) && (value as number) >= 0)],
  ["locked", flag],
  ["status", (value) => !value || IMAGE_STATUSES.has(value), new Set([IMAGE])],
]

/** The text of a drawing file that holds `elements` alone. */
export function drawingFileOf(elements: readonly unknown[]): string {
  return JSON.stringify({ type: FILE_TYPE, version: FORMAT_VERSION, elements, appState: {}, files: {} })
}

/** The drawing the file `text` of `size` bytes holds, within `DRAWING_LIMITS`. */
export function openDrawing(text: string, size: number): OpenedDrawing {
  try {
    return opened(text, size)
  } catch (error) {
    return { refused: `${UNREADABLE}: ${capped(error instanceof Error ? error.message : String(error))}` }
  }
}

function opened(text: string, size: number): OpenedDrawing {
  if (size > DRAWING_LIMITS.bytes) return { refused: TOO_LARGE }
  if (text.charCodeAt(0) === BYTE_ORDER_MARK) return { refused: BYTE_ORDER }
  const scan = scanned(text)
  if (typeof scan === "string") return { refused: scan }
  let document: unknown
  try {
    document = JSON.parse(text)
  } catch (error) {
    return { refused: notDrawing(capped(error instanceof Error ? error.message : String(error))) }
  }
  if (!isFields(document)) return { refused: notDrawing("the file is not a JSON object") }
  if (document.type !== FILE_TYPE) return { refused: notDrawing(`its type is not "${FILE_TYPE}"`) }
  const { elements, appState, files } = document
  if (!Array.isArray(elements)) return { refused: notDrawing("it has no elements list") }
  if (!elements.every(isFields)) return { refused: notDrawing("an element is not a JSON object") }
  if (elements.length > DRAWING_LIMITS.elements) return { refused: TOO_MANY_ELEMENTS }
  const problem = unknownTypes(elements) ?? firstProblem(elements) ?? crowdedContainer(elements) ?? labelProblem(elements) ?? reroutedArrow(elements)
  if (problem) return { refused: problem }
  const records = isFields(files) ? files : {}
  const images = drawnImages(elements, records)
  if ("refused" in images) return images
  const file = fileBytesOf(size, scan, records, images.unshown)
  const work = drawingWork(elements, images.images, file, DRAWING_LIMITS.pixels)
  if (!withinWork(work.total)) return { refused: `${TOO_COMPLEX} ${work.largest}` }
  const shown = elements.filter((element) => !element.isDeleted)
  const scene = {
    elements: shown.map((element) => (PAGES.has(kindOf(element)) || kindOf(element) === AI_FRAME ? withoutCustomData(element) : element)),
    background: isFields(appState) && typeof appState.viewBackgroundColor === "string" ? appState.viewBackgroundColor : DEFAULT_BACKGROUND,
    settings: isFields(appState) ? settingsOf(appState) : {},
    files: images.files,
    images: images.images,
    area: work.area,
    file,
  }
  const leftOut = new Map<LeftOut, number>()
  const pages = shown.filter((element) => PAGES.has(kindOf(element)) && drawn(element)).length
  const aiFrames = shown.filter((element) => kindOf(element) === AI_FRAME && drawn(element)).length
  if (pages > 0) leftOut.set("embeds", pages)
  if (aiFrames > 0) leftOut.set("aiFrames", aiFrames)
  for (const [gap, count] of images.gaps) leftOut.set(gap, count)
  return { scene, readOnly: readOnly(document.version, elements), leftOut }
}

/** The settings `appState` keeps that the pinned editor reads back, without any other state, such as
 * an open sidebar or dialog, and without a setting of another type. */
function settingsOf({ gridSize, gridStep, gridModeEnabled, lockedMultiSelections }: Fields): DrawingSettings {
  const settings: DrawingSettings = {}
  if (Number.isInteger(gridSize) && inRange(gridSize, 1, MAX_GRID)) settings.gridSize = gridSize as number
  if (Number.isInteger(gridStep) && inRange(gridStep, 1, MAX_GRID)) settings.gridStep = gridStep as number
  if (typeof gridModeEnabled === "boolean") settings.gridModeEnabled = gridModeEnabled
  if (isFields(lockedMultiSelections) && Object.values(lockedMultiSelections).every((locked) => locked === true))
    settings.lockedMultiSelections = lockedMultiSelections as Record<string, true>
  return settings
}

/** Why a picture of `scene` in at most `pixels`, framed on `frame` or else whole, would take too long
 * to draw, or null. */
export function overBudget({ elements, images, file }: DrawingScene, pixels: number, frame?: Frame): string | null {
  const work = drawingWork(elements, images, file, pixels, frame)
  return withinWork(work.total) ? null : `${TOO_COMPLEX} ${work.largest}`
}

/** The bytes of a file of `size` bytes that cost time to parse, `whitespace` of them whitespace
 * outside strings, which parses at a price of its own. A data URL among its `files`' records parses at
 * little cost, so its length, in UTF-16 units, is left out, unless its record is one of `unshown`,
 * which the gate decodes and reads without drawing, at a cost its bytes bound. */
export function fileBytesOf(size: number, whitespace: number, files: Fields, unshown: ReadonlySet<string>): FileBytes {
  const outsideURLs = Object.entries(files).reduce<number>((bytes, [id, record]) => bytes - (isFields(record) && typeof record.dataURL === "string" && !unshown.has(id) ? record.dataURL.length : 0), size)
  return { tokens: outsideURLs - whitespace, whitespace }
}

function withinWork(total: number): boolean {
  return Number.isFinite(total) && total <= DRAWING_LIMITS.work
}

/** How a picture says what it draws in place of what it leaves out. */
export function omissions(leftOut: LeftOutCounts): string[] {
  return [...leftOut].map(([kind, count]) => leftOutText(kind, count))
}

/** How a picture says it draws `count` of what `kind` names in place of what it leaves out. */
export function leftOutText(kind: LeftOut, count: number): string {
  return count === 1 ? `1 ${LEFT_OUT[kind][0]}` : `${count} ${LEFT_OUT[kind][1]}`
}

/** Why the editor must not write `drawing` back once a picture of it leaves out `leftOut`. */
export function readOnlyReasons(drawing: Extract<OpenedDrawing, { scene: unknown }>, leftOut: LeftOutCounts = drawing.leftOut): string[] {
  return [...drawing.readOnly, ...omissions(leftOut)]
}

/** Why the types this build does not know keep the drawing from opening, naming a few in the order
 * the file holds them and counting the rest, or null. */
function unknownTypes(elements: readonly Fields[]): string | null {
  const unknown = new Set<string>()
  for (const element of elements) if (!KNOWN_TYPES.has(kindOf(element))) unknown.add(kindOf(element))
  if (unknown.size === 0) return null
  const shown = [...unknown].slice(0, MAX_NAMED_TYPES).map((kind) => JSON.stringify(capped(kind)))
  if (unknown.size > MAX_NAMED_TYPES) shown.push(`and ${unknown.size - MAX_NAMED_TYPES} more`)
  return `${UNKNOWN_TYPES}: ${shown.join(", ")}`
}

/** Why the first element that keeps the drawing from opening does, or null. Deleted elements are
 * held to the same bounds: an editor restores them too. */
function firstProblem(elements: readonly Fields[]): string | null {
  for (const element of elements) {
    const problem = elementProblem(element)
    if (problem) return `element ${quoted(element.id)} ${problem}`
  }
  return null
}

/** Why `element` keeps the drawing from opening, or null. */
function elementProblem(element: Fields): string | null {
  const type = kindOf(element)
  const untyped = TYPED.find(([key, check, types]) => (types === undefined || types.has(type)) && element[key] !== undefined && !check(element[key], element))
  if (untyped) return `has its ${untyped[0]} ${UNACCEPTED}`
  if (BINDING_LISTS.some((key) => Array.isArray(element[key]) && (element[key] as unknown[]).length > DRAWING_LIMITS.bindings)) return CROWDED
  if (GEOMETRY.some((key) => !withinBounds(element[key])) || (PATHS.has(type) && !validPoints(element.points))) return OUT_OF_BOUNDS
  if (POINTED.has(type) && !Array.isArray(element.points)) return NO_POINTS
  const points = pointsOf(element)
  if (PATHS.has(type) && points.length > DRAWING_LIMITS.points) return TOO_MANY_POINTS
  if (LINEAR.has(type) && linearSpan(element, points) > DRAWING_LIMITS.linearSpan) return TOO_LONG
  if (element.fillStyle && !(typeof element.fillStyle === "string" && FILL_STYLES.has(element.fillStyle))) return OTHER_FILL
  if (element.strokeStyle != null && !(typeof element.strokeStyle === "string" && STROKE_STYLES.has(element.strokeStyle))) return OTHER_STROKE
  if (!inRange(element.strokeWidth, 0, DRAWING_LIMITS.strokeWidth)) return STROKE_WIDTH
  if (!inRange(element.roughness, 0, DRAWING_LIMITS.roughness)) return ROUGHNESS
  if (TEXTS.some((key) => element[key] != null && !(typeof element[key] === "string" && encoder.encode(element[key]).length <= DRAWING_LIMITS.textBytes)))
    return LONG_TEXT
  if (FRAMES.has(type) && element.name != null && !(typeof element.name === "string" && element.name.length <= DRAWING_LIMITS.frameName)) return LONG_NAME
  if (typeof element.index === "string" && element.index.length > DRAWING_LIMITS.index) return LONG_INDEX
  if (type === IMAGE && element.scale && !scaledBy(element.scale, FLIPS)) return IMAGE_SCALE
  if (type !== IMAGE && element.scale !== undefined && !scaledBy(element.scale, UNSCALED)) return NON_IMAGE_SCALE
  return (type === TEXT ? textProblem(element) : null) ?? stackedMarks(element, type)
}

/** Why a live element's drawn text stacks too many marks on one letter, or null. */
function stackedMarks(element: Fields, type: string): string | null {
  if (element.isDeleted) return null
  const texts = (DRAWN_TEXTS.get(type) ?? []).map((key) => element[key])
  return texts.some((text) => typeof text === "string" && MARK_STACK_RUN.test((type === EMBEDDABLE ? restoredLink(text) : text).normalize("NFD"))) ? MARK_STACK : null
}

/** An embed's link as restore leaves it for its box to write out, as far as marks go. */
export function restoredLink(link: string): string {
  return link
    .replace(CHARACTER_REFERENCE, (_, code: string) => String.fromCharCode(Number(code)))
    .replace(CONTROL_ENTITY, "")
    .replace(CONTROL_CHARACTER, "")
}

/** Whether `scale` holds two entries, each one of `sides`. */
function scaledBy(scale: unknown, sides: ReadonlySet<unknown>): boolean {
  return Array.isArray(scale) && scale.length === 2 && scale.every((side) => sides.has(side))
}

/** Why a text keeps the drawing from opening once restore reads its font, or null. */
function textProblem(element: Fields): string | null {
  if (typeof element.font === "string" && Number.isNaN(legacyFontSize(element.font))) return LEGACY_FONT
  const fontSize = fontSizeOf(element)
  if (!(fontSize > 0 && fontSize <= DRAWING_LIMITS.coordinate)) return FONT_SIZE
  const lineHeight = lineHeightOf(element)
  if (lineHeight !== null && !inRange(lineHeight, DRAWING_LIMITS.leastLineHeight, DRAWING_LIMITS.lineHeight)) return LINE_HEIGHT
  if (!element.isDeleted && element.width === 0 && element.height === 0 && textOf(element) !== "") return NO_SIZE
  return null
}

/** Why the texts that name one container keep the drawing from opening, or null: an editor that
 * opens the file looks each up in its container's list, deleted or not. */
function crowdedContainer(elements: readonly Fields[]): string | null {
  const texts = new Map<string, number>()
  for (const element of elements) {
    if (kindOf(element) !== TEXT || typeof element.containerId !== "string") continue
    const count = (texts.get(element.containerId) ?? 0) + 1
    if (count > DRAWING_LIMITS.bindings) return `element ${quoted(element.containerId)} ${CROWDED}`
    texts.set(element.containerId, count)
  }
  return null
}

/** Why the texts a picture labels its elements with keep the drawing from opening, or null: a
 * container named by two texts draws one, a text named by two containers draws in each though the
 * editor binds it to one, a label the editor's restore repairs draws otherwise in a picture, a
 * text its container does not draw as its label draws nowhere, and a container whose list the
 * editor's restore repairs to another label draws that one in the editor. */
function labelProblem(elements: readonly Fields[]): string | null {
  const { counts, byId } = drawCounts(elements)
  const labels = new Map<Fields, Set<Fields>>()
  const containers = new Map<Fields, Set<Fields>>()
  const name = (container: Fields | undefined, text: Fields | undefined) => {
    if (!container || !text || kindOf(text) !== TEXT) return
    labels.set(container, (labels.get(container) ?? new Set<Fields>()).add(text))
    containers.set(text, (containers.get(text) ?? new Set<Fields>()).add(container))
  }
  for (const element of counts.keys()) {
    if (kindOf(element) === TEXT && typeof element.containerId === "string") name(byId.get(element.containerId), element)
    for (const id of labelIds(element)) name(element, byId.get(id))
  }
  for (const [container, named] of labels) if (named.size > 1) return `element ${quoted(container.id)} ${TWO_LABELS}`
  for (const [text, named] of containers) if (named.size > 1) return `element ${quoted(text.id)} ${SHARED_LABEL}`
  const holders = new Map<string, Fields[]>()
  for (const element of elements) {
    if (typeof element.id !== "string") continue
    const held = holders.get(element.id)
    if (held) held.push(element)
    else holders.set(element.id, [element])
  }
  const repaired = repairedLabel(elements, [...counts.keys()].filter((element) => kindOf(element) === TEXT), byId, holders)
  if (repaired) return repaired
  for (const [element, draws] of counts) if (draws === 0) return `element ${quoted(element.id)} ${UNDRAWN_LABEL}`
  for (const element of counts.keys()) {
    const drawnLabel = byId.get(firstLabelId(element) ?? "")
    const label = editorLabel(element, holders)
    if (drawnLabel !== label) return `element ${quoted((drawnLabel ?? label)?.id)} ${UNDRAWN_LABEL}`
  }
  return null
}

/** Why a drawn text keeps the drawing from opening because the editor's restore, which repairs
 * labels as a picture's does not, draws it otherwise, or null. The editor links a text to the first
 * element that lists it and lists a text where its container does not, turns a label to its
 * container's angle, and colours a sticky note and its label alike. Each check holds whatever order
 * the repair visits the elements in, so it looks at every element that holds an id, deleted or not. */
function repairedLabel(elements: readonly Fields[], texts: readonly Fields[], byId: ReadonlyMap<string, Fields>, holders: ReadonlyMap<string, readonly Fields[]>): string | null {
  const oneSided = new Set<Fields>()
  for (const lister of elements)
    for (const id of boundIds(lister)) {
      const text = byId.get(id as string)
      const container = text && containerIdOf(text)
      if (text && kindOf(text) === TEXT && (container === null || container !== lister.id)) oneSided.add(text)
    }
  for (const text of texts) {
    const container = byId.get(containerIdOf(text) ?? "")
    if (container && !boundIds(container).includes(text.id)) oneSided.add(text)
  }
  const checks: [string, (text: Fields) => boolean][] = [
    [ONE_SIDED_LABEL, (text) => oneSided.has(text)],
    [LABEL_ANGLE, (text) => labelAngles(text, holders).some((angle) => angle !== numberOf(text.angle))],
    [STICKY_COLOUR, (text) => recoloured(text, holders)],
  ]
  for (const [reason, check] of checks) {
    const text = texts.find(check)
    if (text) return `element ${quoted(text.id)} ${reason}`
  }
  return null
}

/** The angles the editor's restore may turn a text to: for each element that holds the id its
 * container names, 0 on an arrow and the element's own angle otherwise, and 0 when none holds it.
 * A text without a container keeps its own. */
function labelAngles(text: Fields, holders: ReadonlyMap<string, readonly Fields[]>): number[] {
  const container = containerIdOf(text)
  if (container === null) return [numberOf(text.angle)]
  const held = holders.get(container) ?? []
  return held.length === 0 ? [0] : held.map((holder) => (kindOf(holder) === ARROW ? 0 : numberOf(holder.angle)))
}

/** Whether the editor's restore colours a sticky note's label, or the note, otherwise than the file:
 * it gives a transparent label the note's colour and the note its label's. A label keeps an opaque
 * hex colour that each sticky note holding its container's id shares. */
function recoloured(text: Fields, holders: ReadonlyMap<string, readonly Fields[]>): boolean {
  const container = containerIdOf(text)
  const notes = container === null ? [] : (holders.get(container) ?? []).filter((holder) => kindOf(holder) === STICKY_NOTE)
  const colour = strokeColorOf(text)
  return notes.length > 0 && !(typeof colour === "string" && OPAQUE_HEX.test(colour) && notes.every((note) => strokeColorOf(note) === colour))
}

/** Why an elbow arrow keeps the drawing from opening, or null: the editor's restore routes again each
 * one whose points are not at right angles and that no binding holds, and a picture draws the points
 * as they are. A binding holds the arrow when it names the id of an element in the file. */
function reroutedArrow(elements: readonly Fields[]): string | null {
  const ids = new Set(elements.map((element) => element.id).filter((id) => typeof id === "string" && id !== ""))
  const held = (binding: unknown) => isFields(binding) && ids.has(binding.elementId)
  const arrow = elements.find((element) => kindOf(element) === ARROW && element.elbowed === true && drawn(element) && !rightAngled(pointsOf(element)) && !BINDINGS.some((key) => held(element[key])))
  return arrow ? `element ${quoted(arrow.id)} ${ELBOW_ROUTE}` : null
}

/** The images the drawn image elements name that a picture draws, each a `data:` URL typed as its
 * bytes are, its size and the elements that show it, the ids of the `data:` URLs read that it does
 * not draw, and how many elements show as empty boxes for each reason; or why a crop keeps the
 * drawing from opening. Each file is read once, in the order elements first name them, which is the
 * order they take the drawing's pixels in. */
export function drawnImages(elements: readonly Fields[], files: Fields): { files: Record<string, ImageFile>; images: Map<string, DrawnImage>; unshown: Set<string>; gaps: Map<ImageGap, number> } | { refused: string } {
  const read = new Map<string, { gap: ImageGap } | { file: ImageFile; size: ImageSize }>()
  const dictionary: Record<string, ImageFile> = Object.create(null)
  const images = new Map<string, DrawnImage>()
  const unshown = new Set<string>()
  const gaps = new Map<ImageGap, number>()
  let pixels = 0
  for (const element of elements) {
    if (kindOf(element) !== IMAGE || !drawn(element)) continue
    const id = typeof element.fileId === "string" ? element.fileId : ""
    let image = read.get(id)
    if (!image) {
      image = imageFile(id, files, pixels)
      read.set(id, image)
      if ("file" in image) {
        pixels += image.size.width * image.size.height
        dictionary[id] = image.file
        images.set(id, { size: image.size, elements: 0 })
      } else if (image.gap !== "elsewhere") unshown.add(id)
    }
    if ("gap" in image) {
      gaps.set(image.gap, (gaps.get(image.gap) ?? 0) + 1)
      continue
    }
    if (!cropWithin(element.crop, image.size)) return { refused: `element ${quoted(element.id)} ${CROP}` }
    const shown = images.get(id)
    if (shown) shown.elements++
  }
  return { files: dictionary, images, unshown, gaps }
}

/** The image the file holds under `id`, once `pixels` are taken by images before it, or why it
 * shows as an empty box. */
function imageFile(id: string, files: Fields, pixels: number): { gap: ImageGap } | { file: ImageFile; size: ImageSize } {
  const held = id !== "" && Object.hasOwn(files, id) ? files[id] : null
  const url = isFields(held) && typeof held.dataURL === "string" && held.dataURL.startsWith(DATA_URL) ? held.dataURL : null
  if (url === null) return { gap: "elsewhere" }
  const size = imageSize(url)
  if (size === null) return { gap: "unread" }
  const decoded = size.width * size.height
  if (decoded > DRAWING_LIMITS.imagePixels) return { gap: "large" }
  if (pixels + decoded > DRAWING_LIMITS.drawingImagePixels) return { gap: "past" }
  const dataURL = `${DATA_URL}${size.type}${url.slice(url.indexOf(BASE64_MARK))}`
  return { file: { id, mimeType: size.type, dataURL }, size }
}

/** Whether a crop, when an element sets one, keeps to the pixels of the image it crops. */
function cropWithin(crop: unknown, { width, height }: { width: number; height: number }): boolean {
  if (crop == null) return true
  if (!isFields(crop)) return false
  const [x, y, cropWidth, cropHeight] = CROP_FIELDS.map((key) => crop[key] as number)
  return x >= 0 && y >= 0 && cropWidth > 0 && cropHeight > 0 && x + cropWidth <= width && y + cropHeight <= height
}

function binding(value: unknown): boolean {
  return (
    value === null ||
    (isFields(value) && (value.elementId == null || typeof value.elementId === "string") && (!value.mode || BIND_MODES.has(value.mode)) && (value.fixedPoint == null || pair(value.fixedPoint)))
  )
}

/** Whether `value` is a segment an elbow arrow of `points` points keeps in place: its number among
 * the arrow's segments, from 1 for the one that ends at its second point, and the points it starts and
 * ends at. */
function fixedSegment(value: unknown, points: number): boolean {
  return isFields(value) && Number.isInteger(value.index) && (value.index as number) >= 1 && (value.index as number) < points && pair(value.start) && pair(value.end)
}

function pair(value: unknown): boolean {
  return Array.isArray(value) && value.length === 2 && value.every((number) => typeof number === "number")
}

function flag(value: unknown): boolean {
  return value === null || typeof value === "boolean"
}

function strings(value: unknown): boolean {
  return Array.isArray(value) && value.every((entry) => typeof entry === "string")
}

/** Whether the pinned restore keeps every point of a path: each a pair of numbers within bounds. */
function validPoints(points: unknown): boolean {
  if (points == null) return true
  return Array.isArray(points) && points.every((point) => Array.isArray(point) && point.length === 2 && point.every((value) => value != null && withinBounds(value)))
}

/** How far a line or arrow reaches across or down, as restore measures it before it deletes a long one. */
function linearSpan(element: Fields, points: readonly (readonly number[])[]): number {
  if (points.length < 2) return Math.max(Math.abs(Number(element.width ?? 0)), Math.abs(Number(element.height ?? 0)))
  let [left, top, right, bottom] = [Infinity, Infinity, -Infinity, -Infinity]
  for (const [x, y] of points) {
    left = Math.min(left, x)
    top = Math.min(top, y)
    right = Math.max(right, x)
    bottom = Math.max(bottom, y)
  }
  return Math.max(right - left, bottom - top)
}

function withinBounds(value: unknown): boolean {
  return value == null || (typeof value === "number" && Math.abs(value) <= DRAWING_LIMITS.coordinate)
}

function inRange(value: unknown, least: number, most: number): boolean {
  return value == null || (typeof value === "number" && value >= least && value <= most)
}

function withoutCustomData(element: Fields): Fields {
  const { customData: _customData, ...rest } = element
  return rest
}

/** Why the editor must not write a drawing back that it can draw: a format version other than the
 * one it writes, the binding schema of another version, or elements it could not address. */
function readOnly(version: unknown, elements: readonly Fields[]): string[] {
  const reasons: string[] = []
  if (version !== FORMAT_VERSION) reasons.push(`it is format version ${versionText(version)}, and this build writes only version ${FORMAT_VERSION}`)
  const otherBindings = elements.some((element) =>
    BINDINGS.some((key) => {
      const bound = element[key]
      return isFields(bound) && OTHER_BINDING_FIELDS.some((field) => Object.hasOwn(bound, field))
    }))
  if (otherBindings) reasons.push(OTHER_BINDINGS)
  const ids = elements.map(({ id }) => id)
  if (ids.some((id) => typeof id !== "string" || id === "") || new Set(ids).size !== ids.length) reasons.push(UNADDRESSED)
  return reasons
}

/** A format version as a reason quotes it: a scalar as it is, cut short, and other values by kind. */
function versionText(version: unknown): string {
  if (version === undefined) return NO_VERSION
  if (Array.isArray(version)) return "a list"
  if (isFields(version)) return "an object"
  return typeof version === "string" ? JSON.stringify(capped(version)) : String(version)
}

/** Why the `drawing` module's JSON parser refuses the JSON `text`, which a browser reads, or else
 * how many characters of whitespace the text holds outside strings. The parser refuses lists and
 * objects nested deeper than the limit, an escape of half a surrogate pair, a number past the
 * binary64 range, and a key `serde_json` reads as raw JSON. The first the text holds counts, as the
 * parser meets them. It reads the text before it is parsed, since parsing millions of nested lists
 * takes over a second. */
function scanned(text: string): string | number {
  const lone = loneSurrogate(text)
  let depth = 0
  let scalar = 0
  let exponent = false
  let string = 0
  let whitespace = 0
  for (let index = 0; index < text.length; index++) {
    const code = text.charCodeAt(index)
    const role = code < ASCII ? ROLES[code] : SCALAR
    if (role === SCALAR) continue
    if (role === WHITESPACE) {
      whitespace++
      continue
    }
    if (role === EXPONENT) {
      exponent ||= digit(text.charCodeAt(index - 1))
      continue
    }
    if (pastBinary64(text, scalar, index, exponent)) return NUMBER_RANGE
    exponent = false
    if (role === STRING) {
      string = index
      index = closingQuote(text, index)
    } else if (role === OPENS) depth++
    else if (role === CLOSES) depth--
    else if (role === ENDS_KEY && spellsRawValueKey(text, string, scalar - 1)) return RAW_VALUE
    if (depth > DRAWING_LIMITS.depth) return TOO_DEEP
    if (index >= lone) return LONE_SURROGATE
    scalar = index + 1
  }
  return pastBinary64(text, scalar, text.length, exponent) ? NUMBER_RANGE : whitespace
}

/** The role of each ASCII character outside strings: a quote opens a string, punctuation ends a
 * scalar, a colon ends a key as well, an exponent's letter may make a number past binary64, and the
 * four characters JSON reads as whitespace are counted. */
function characterRoles(): Uint8Array {
  const roles = new Uint8Array(ASCII)
  roles[QUOTE] = STRING
  roles[OPEN_LIST] = roles[OPEN_OBJECT] = OPENS
  roles[CLOSE_LIST] = roles[CLOSE_OBJECT] = CLOSES
  roles[COMMA] = SEPARATES
  roles[COLON] = ENDS_KEY
  roles[LOWER_E] = roles[UPPER_E] = EXPONENT
  roles[SPACE] = roles[TAB] = roles[LINE_FEED] = roles[CARRIAGE_RETURN] = WHITESPACE
  return roles
}

/** Whether a string from the quote at `open` closes at `close` of the JSON `text` and reads as
 * `RAW_VALUE_KEY` once its escapes are read, as `serde_json` reads a key before it compares it. */
function spellsRawValueKey(text: string, open: number, close: number): boolean {
  const length = close - open - 1
  if (text.charCodeAt(close) !== QUOTE || length < RAW_VALUE_KEY.length || length > LONGEST_RAW_VALUE_SPELLING) return false
  if (length === RAW_VALUE_KEY.length) return text.startsWith(RAW_VALUE_KEY, open + 1)
  const first = text.charCodeAt(open + 1)
  if (first !== DOLLAR && first !== BACKSLASH) return false
  try {
    return JSON.parse(text.slice(open, close + 1)) === RAW_VALUE_KEY
  } catch {
    return false
  }
}

/** Where the first escape of half a surrogate pair in the JSON `text` starts, or Infinity when it
 * holds none: a high half that an escape of a low half does not follow at once, or a low half that
 * does not follow a high one. */
function loneSurrogate(text: string): number {
  const escapes = new RegExp(SURROGATE_ESCAPES)
  for (let match = escapes.exec(text); match !== null; match = escapes.exec(text)) {
    if (backslashesBefore(text, match.index) % 2 === 1) escapes.lastIndex = match.index + ESCAPE_LENGTH
    else if (match[0].length === ESCAPE_LENGTH) return match.index
  }
  return Infinity
}

/** Whether the scalar from `start` to `end` of the JSON `text` is a number a browser reads as an
 * infinity. Only one with an exponent or longer than `LONGEST_FINITE` can be. */
function pastBinary64(text: string, start: number, end: number, exponent: boolean): boolean {
  return (exponent || end - start > LONGEST_FINITE) && Math.abs(Number(text.slice(start, end))) === Infinity
}

function digit(code: number): boolean {
  return code >= ZERO && code <= NINE
}

/** Where the JSON string that opens at `start` in `text` closes, or the text's length. */
function closingQuote(text: string, start: number): number {
  for (let end = text.indexOf('"', start + 1); end !== -1; end = text.indexOf('"', end + 1)) if (backslashesBefore(text, end) % 2 === 0) return end
  return text.length
}

/** How many backslashes run in `text` right before `index`. */
function backslashesBefore(text: string, index: number): number {
  let count = 0
  while (text.charCodeAt(index - 1 - count) === BACKSLASH) count++
  return count
}

function notDrawing(problem: string): string {
  return `${NOT_DRAWING}: ${problem}`
}

function quoted(id: unknown): string {
  return typeof id === "string" ? JSON.stringify(capped(id)) : "without an id"
}

/** `text` cut to its first `MAX_QUOTED_CHARS` characters. */
export function capped(text: string): string {
  let cut = 0
  let count = 0
  for (const character of text) {
    if (count === MAX_QUOTED_CHARS) return `${text.slice(0, cut)}${ELLIPSIS}`
    cut += character.length
    count++
  }
  return text
}
