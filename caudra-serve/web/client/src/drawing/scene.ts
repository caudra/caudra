import { imageSize } from "./image-size"
import { DRAWING_LIMITS } from "./limits"
import { drawingWork, type Frame } from "./work"

/** The file format version the pinned Excalidraw reads and writes. */
const FORMAT_VERSION = 2
const FILE_TYPE = "excalidraw"
const DEFAULT_BACKGROUND = "#ffffff"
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
const LINEAR: ReadonlySet<string> = new Set(["line", "draw", "arrow"])
/** The fill styles the pinned version draws. rough.js would draw others it was never meant to. */
const FILL_STYLES: ReadonlySet<string> = new Set(["hachure", "cross-hatch", "solid", "zigzag"])
const GEOMETRY = ["x", "y", "width", "height", "angle", "fontSize"]
const TEXTS = ["text", "originalText", "link"]
const BINDING_LISTS = ["boundElements", "boundElementIds"]
const BINDINGS = ["startBinding", "endBinding"]
/** Binding fields of the schema 0.18.1 and older write, which the pinned version rewrites. */
const OTHER_BINDING_FIELDS = ["focus", "gap"]
const IMAGE = "image"
const TEXT = "text"
const BYTE_ORDER_MARK = 0xfeff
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
export const NOT_DRAWING = "it is not an Excalidraw drawing"
export const TOO_MANY_ELEMENTS = `it holds over ${counted(DRAWING_LIMITS.elements)} elements`
export const UNKNOWN_TYPES = "it holds element types this build does not know"
export const OUT_OF_BOUNDS = `has a position, size, angle, font size, or point that is not a number within ±${counted(DRAWING_LIMITS.coordinate)}`
export const TOO_LONG = `is over ${counted(DRAWING_LIMITS.linearSpan)} units across, which this Excalidraw version does not draw`
export const STROKE_WIDTH = `has a stroke width outside 0 to ${DRAWING_LIMITS.strokeWidth}`
export const ROUGHNESS = `has a roughness outside 0 to ${DRAWING_LIMITS.roughness}`
export const TOO_MANY_POINTS = `has over ${counted(DRAWING_LIMITS.points)} points`
export const LONG_TEXT = `has a text or link that is not text or is over ${DRAWING_LIMITS.textBytes / 1024} KiB`
export const LONG_NAME = `has a name that is not text or is over ${counted(DRAWING_LIMITS.frameName)} characters`
export const CROWDED = `has over ${counted(DRAWING_LIMITS.bindings)} elements bound to it`
export const OTHER_FILL = "uses a fill style this Excalidraw version does not draw"
export const TOO_COMPLEX = "it is too complex to draw, mostly because of its"
export const UNREADABLE = "it could not be read"
export const OTHER_BINDINGS = "its arrow bindings use the schema of another Excalidraw version"
export const UNADDRESSED = "some of its elements have no id or share one"
export const AI_FRAMES = "it holds AI frames, which this build never edits"
/** What a picture shows as empty boxes, one and many, by why. */
export const LEFT_OUT = {
  embeds: ["web embed", "web embeds"],
  elsewhere: ["image the file does not hold", "images the file does not hold"],
  unread: ["image that is not a PNG, JPEG, GIF, or WebP file", "images that are not PNG, JPEG, GIF, or WebP files"],
  large: [`image over ${DRAWING_LIMITS.imagePixels / MEGAPIXEL} megapixels`, `images over ${DRAWING_LIMITS.imagePixels / MEGAPIXEL} megapixels`],
  past: [
    `image beyond the ${DRAWING_LIMITS.drawingImagePixels / MEGAPIXEL} megapixels a drawing's images may hold`,
    `images beyond the ${DRAWING_LIMITS.drawingImagePixels / MEGAPIXEL} megapixels a drawing's images may hold`,
  ],
} as const

type Fields = Readonly<Record<string, unknown>>
export type LeftOut = keyof typeof LEFT_OUT
type ImageGap = Exclude<LeftOut, "embeds">

/** A drawing's scene as the package's own restore takes it: the elements, with embeds stripped of
 * the data an editor would render, the canvas colour, and the images that draw. */
export interface DrawingScene {
  elements: readonly Fields[]
  /** The canvas colour the file sets. */
  background: string
  /** The images a picture draws, by id, each typed as its bytes are. */
  files: Fields
}

/** A drawing file once opened: its scene, why this build must not write it back, and what a picture
 * of it shows as empty boxes, which the reasons name too; or why it does not draw at all. A picture
 * never leaves anything out without saying so. */
export type OpenedDrawing = { scene: DrawingScene; readOnly: string[]; omitted: string[] } | { refused: string }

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
  const unknown = [...new Set(elements.map(kindOf).filter((kind) => !KNOWN_TYPES.has(kind)))].sort()
  if (unknown.length > 0) return { refused: `${UNKNOWN_TYPES}: ${named(unknown)}` }
  const problem = firstProblem(elements)
  if (problem) return { refused: problem }
  const { drawn, gaps } = drawnImages(elements, isFields(files) ? files : {})
  const scene = {
    elements: elements.map((element) => (PAGES.has(kindOf(element)) || kindOf(element) === AI_FRAME ? withoutCustomData(element) : element)),
    background: isFields(appState) && typeof appState.viewBackgroundColor === "string" ? appState.viewBackgroundColor : DEFAULT_BACKGROUND,
    files: drawn,
  }
  const tooComplex = overBudget(scene, DRAWING_LIMITS.pixels)
  if (tooComplex) return { refused: tooComplex }
  const pages = elements.filter((element) => !element.isDeleted && PAGES.has(kindOf(element))).length
  const omitted = [...(pages > 0 ? [leftOutText("embeds", pages)] : []), ...[...gaps].map(([gap, count]) => leftOutText(gap, count))]
  const aiFrames = elements.some((element) => kindOf(element) === AI_FRAME)
  return { scene, readOnly: [...readOnly(document.version, elements), ...(aiFrames ? [AI_FRAMES] : []), ...omitted], omitted }
}

/** Why a picture of `scene` in at most `pixels`, framed on `frame` or else whole, would take too long
 * to draw, or null. */
export function overBudget({ elements, files }: DrawingScene, pixels: number, frame?: Frame): string | null {
  const work = drawingWork(elements, files, pixels, frame)
  return work.total > DRAWING_LIMITS.work ? `${TOO_COMPLEX} ${work.largest}` : null
}

/** How a picture says it shows `count` of what `kind` names as empty boxes. */
export function leftOutText(kind: LeftOut, count: number): string {
  return count === 1 ? `1 ${LEFT_OUT[kind][0]} shows as an empty box` : `${count} ${LEFT_OUT[kind][1]} show as empty boxes`
}

/** Why the first element that keeps the drawing from opening does, or null. */
function firstProblem(elements: readonly Fields[]): string | null {
  for (const element of elements) {
    const problem = elementProblem(element)
    if (problem) return problem
  }
  return crowdedContainer(elements)
}

/** Why `element` keeps the drawing from opening, or null. Deleted elements never draw, so only
 * their bindings, which restore still reads, count. */
function elementProblem(element: Fields): string | null {
  const who = `element ${quoted(element.id)}`
  if (BINDING_LISTS.some((key) => Array.isArray(element[key]) && (element[key] as unknown[]).length > DRAWING_LIMITS.bindings))
    return `${who} ${CROWDED}`
  if (element.isDeleted) return null
  const type = kindOf(element)
  if (GEOMETRY.some((key) => !withinBounds(element[key])) || (PATHS.has(type) && !validPoints(element.points))) return `${who} ${OUT_OF_BOUNDS}`
  const points = Array.isArray(element.points) ? (element.points as number[][]) : []
  if (PATHS.has(type) && points.length > DRAWING_LIMITS.points) return `${who} ${TOO_MANY_POINTS}`
  if (LINEAR.has(type) && linearSpan(element, points) > DRAWING_LIMITS.linearSpan) return `${who} ${TOO_LONG}`
  if (element.fillStyle && !(typeof element.fillStyle === "string" && FILL_STYLES.has(element.fillStyle))) return `${who} ${OTHER_FILL}`
  if (!inRange(element.strokeWidth, DRAWING_LIMITS.strokeWidth)) return `${who} ${STROKE_WIDTH}`
  if (!inRange(element.roughness, DRAWING_LIMITS.roughness)) return `${who} ${ROUGHNESS}`
  if (TEXTS.some((key) => element[key] != null && !(typeof element[key] === "string" && encoder.encode(element[key]).length <= DRAWING_LIMITS.textBytes)))
    return `${who} ${LONG_TEXT}`
  if (FRAMES.has(type) && element.name != null && !(typeof element.name === "string" && element.name.length <= DRAWING_LIMITS.frameName))
    return `${who} ${LONG_NAME}`
  return null
}

/** Why the texts that name one container keep the drawing from opening, or null. */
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

/** The images the drawn image elements name that a picture draws, each a `data:` URL typed as its
 * bytes are, and how many elements show as empty boxes for each reason. */
function drawnImages(elements: readonly Fields[], files: Fields): { drawn: Record<string, Fields>; gaps: Map<ImageGap, number> } {
  const drawn: Record<string, Fields> = {}
  const refused = new Map<string, ImageGap>()
  const gaps = new Map<ImageGap, number>()
  let pixels = 0
  for (const element of elements) {
    if (element.isDeleted || kindOf(element) !== IMAGE) continue
    const id = typeof element.fileId === "string" ? element.fileId : ""
    if (!Object.hasOwn(drawn, id) && !refused.has(id)) {
      const file = Object.hasOwn(files, id) ? files[id] : null
      const url = isFields(file) && typeof file.dataURL === "string" && file.dataURL.startsWith(DATA_URL) ? file.dataURL : null
      const size = url === null ? null : imageSize(url)
      const decoded = size ? size.width * size.height : 0
      const gap = !url ? "elsewhere" : !size ? "unread" : decoded > DRAWING_LIMITS.imagePixels ? "large" : pixels + decoded > DRAWING_LIMITS.drawingImagePixels ? "past" : null
      if (gap) refused.set(id, gap)
      else if (url && size && isFields(file)) {
        pixels += decoded
        drawn[id] = { ...file, mimeType: size.type, dataURL: `${DATA_URL}${size.type}${url.slice(url.indexOf(BASE64_MARK))}` }
      }
    }
    const gap = refused.get(id)
    if (gap) gaps.set(gap, (gaps.get(gap) ?? 0) + 1)
  }
  return { drawn, gaps }
}

/** Whether the pinned restore keeps every point of a path: each a pair of numbers within bounds. */
function validPoints(points: unknown): boolean {
  if (points == null) return true
  return Array.isArray(points) && points.every((point) => Array.isArray(point) && point.length === 2 && point.every(withinBounds))
}

/** How far a line or arrow reaches across or down, as restore measures it before it deletes a long one. */
function linearSpan(element: Fields, points: readonly number[][]): number {
  if (points.length < 2) return Math.max(Math.abs(Number(element.width ?? 0)), Math.abs(Number(element.height ?? 0)))
  const xs = points.map(([x]) => x)
  const ys = points.map(([, y]) => y)
  return Math.max(Math.max(...xs) - Math.min(...xs), Math.max(...ys) - Math.min(...ys))
}

function withinBounds(value: unknown): boolean {
  return value == null || (typeof value === "number" && Math.abs(value) <= DRAWING_LIMITS.coordinate)
}

function inRange(value: unknown, most: number): boolean {
  return value == null || (typeof value === "number" && value >= 0 && value <= most)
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
      const binding = element[key]
      return isFields(binding) && OTHER_BINDING_FIELDS.some((field) => Object.hasOwn(binding, field))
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

function notDrawing(problem: string): string {
  return `${NOT_DRAWING}: ${problem}`
}

function kindOf(element: Fields): string {
  return typeof element.type === "string" ? element.type : ""
}

function named(kinds: string[]): string {
  const shown = kinds.slice(0, MAX_NAMED_TYPES).map((kind) => JSON.stringify(capped(kind)))
  if (kinds.length > MAX_NAMED_TYPES) shown.push(`and ${kinds.length - MAX_NAMED_TYPES} more`)
  return shown.join(", ")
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

function isFields(value: unknown): value is Fields {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}
