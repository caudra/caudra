import { imageSize } from "./image-size"
import { DRAWING_COSTS, DRAWING_LIMITS } from "./limits"

const OUTLINED: ReadonlySet<string> = new Set(["rectangle", "diamond", "ellipse", "iframe", "embeddable", "stickynote", "frame", "magicframe"])
const FILLED: ReadonlySet<string> = new Set(["rectangle", "diamond", "ellipse", "iframe", "embeddable", "stickynote", "line", "draw", "freedraw"])
const LINEAR: ReadonlySet<string> = new Set(["line", "draw", "arrow"])
const FRAMES: ReadonlySet<string> = new Set(["frame", "magicframe"])
const FREEDRAW = "freedraw"
const TEXT = "text"
const IMAGE = "image"
const EMBEDDABLE = "embeddable"
/** The fill patterns rough.js draws line by line, with the passes each takes. */
const PATTERN_PASSES: Readonly<Record<string, number>> = { hachure: 1, "cross-hatch": 2, zigzag: 2 }
const TRANSPARENT = "transparent"
/** The stroke width restore gives an element that sets none. */
const DEFAULT_STROKE_WIDTH = 2
/** rough.js spaces fill lines four stroke widths apart, and never closer than this. */
const GAP_PER_STROKE_WIDTH = 4
const MIN_GAP = 0.1
/** rough.js draws each outline and fill line twice. */
const STROKE_PASSES = 2
/** The edges of a rectangle, which the measured cost of a fill's scan assumes. */
const SCAN_EDGES = 4
/** How far apart the ends of a line or stroke are when the pinned version closes it and fills it. */
const LOOP_DISTANCE = 8
/** A freehand stroke is about this many stroke widths wide. */
const FREEDRAW_WIDTH = 5
const DASH_PERIODS: Readonly<Record<string, number>> = { dashed: 16, dotted: 7.5 }
/** How much `pictureScale` shrinks a scale at a time until the rounded picture fits. */
const SHRINK = 0.995

type Fields = Readonly<Record<string, unknown>>

/** What a share of a drawing's cost goes to, as a reason names it. */
export type WorkPart = "elements" | "points" | "text" | "fill patterns" | "dashed outlines" | "outlines" | "overlapping fills" | "images"

/** A drawing's estimated cost to draw, in microseconds, and the part that costs the most. */
export interface Work {
  total: number
  largest: WorkPart
}

/** An area of the scene a picture frames. */
export interface Frame {
  x: number
  y: number
  width: number
  height: number
}

interface Shape {
  type: string
  element: Fields
  left: number
  top: number
  width: number
  height: number
  points: readonly (readonly number[])[]
}

/** What drawing the elements and images of a scene costs at the scale a picture of at most `pixels`
 * draws it at, framed on `frame` or else on the whole drawing. The elements must have passed
 * `openDrawing`'s checks. */
export function drawingWork(elements: readonly Fields[], files: Fields, pixels: number, frame?: Frame): Work {
  const shapes = elements.filter((element) => !element.isDeleted).map(shapeOf)
  const { width: frameWidth, height: frameHeight } = frame ?? sceneBounds(shapes)
  const scale = pictureScale(frameWidth, frameHeight, pixels)
  const parts = new Map<WorkPart, number>([["elements", 0]])
  const add = (part: WorkPart, cost: number) => parts.set(part, (parts.get(part) ?? 0) + cost)
  const decoded = new Set<string>()
  for (const shape of shapes) {
    const { type, element, width, height, points } = shape
    const strokeWidth = numberOf(element.strokeWidth) || DEFAULT_STROKE_WIDTH
    const length = LINEAR.has(type) || type === FREEDRAW ? pathLength(points) : OUTLINED.has(type) ? 2 * (width + height) : 0
    add("elements", (DRAWING_COSTS.element[type] ?? 0) + (element.elbowed === true ? DRAWING_COSTS.elbowRoute : 0))
    if (LINEAR.has(type)) add("points", points.length * (DRAWING_COSTS.linearPoint + length * scale * DRAWING_COSTS.linearCrossing))
    if (type === FREEDRAW) {
      add("points", points.length * (DRAWING_COSTS.freedrawPoint + length * scale * DRAWING_COSTS.freedrawCrossing))
      add("outlines", 2 * length * scale * DRAWING_COSTS.freedrawPixel)
      add("overlapping fills", length * scale * Math.max(1, FREEDRAW_WIDTH * strokeWidth * scale) * DRAWING_COSTS.coverPixel)
    } else if (length > 0) {
      const drawn = STROKE_PASSES * length * scale
      add("outlines", drawn * DRAWING_COSTS.strokePixel + drawn * Math.max(1, strokeWidth * scale) * DRAWING_COSTS.coverPixel)
      const period = DASH_PERIODS[String(element.strokeStyle)]
      if (period !== undefined) add("dashed outlines", (length / (period + strokeWidth)) * DRAWING_COSTS.dash)
    }
    if (type === TEXT) add("text", textLength(element.text) * DRAWING_COSTS.character)
    if (type === EMBEDDABLE) add("text", textLength(element.link) * DRAWING_COSTS.character)
    if (FRAMES.has(type)) add("text", textLength(element.name) ** 2 * DRAWING_COSTS.frameNameSquared)
    if (type === TEXT || type === IMAGE) add("overlapping fills", width * height * scale * scale * DRAWING_COSTS.coverPixel)
    if (type === IMAGE && typeof element.fileId === "string" && !decoded.has(element.fileId)) {
      decoded.add(element.fileId)
      const file = files[element.fileId]
      const size = isFields(file) && typeof file.dataURL === "string" ? imageSize(file.dataURL) : null
      if (size) add("images", size.width * size.height * DRAWING_COSTS.imagePixel)
    }
    if (filled(shape)) {
      add("overlapping fills", width * height * scale * scale * DRAWING_COSTS.coverPixel)
      const passes = PATTERN_PASSES[String(element.fillStyle)]
      if (passes !== undefined) add("fill patterns", patternCost(shape, strokeWidth, passes, scale))
    }
  }
  const total = [...parts.values()].reduce((sum, cost) => sum + cost, DRAWING_COSTS.picture)
  const [largest] = [...parts].reduce((most, part) => (part[1] > most[1] ? part : most))
  return { total, largest }
}

/** What a fill pattern costs: rough.js scans the shape a scene unit at a time, a step per gap when
 * the gap is under one, testing each edge, then draws a line per gap. */
function patternCost({ width, height, points }: Shape, strokeWidth: number, passes: number, scale: number): number {
  const gap = Math.max(GAP_PER_STROKE_WIDTH * strokeWidth, MIN_GAP)
  const extent = width + height
  const edges = Math.max(SCAN_EDGES, points.length)
  const scan = extent * Math.max(1, 1 / gap) * (edges / SCAN_EDGES) * DRAWING_COSTS.fillScan
  const lines = (extent / gap) * DRAWING_COSTS.fillLine
  const drawn = STROKE_PASSES * ((width * height) / gap) * scale
  const paint = drawn * DRAWING_COSTS.strokePixel + drawn * Math.max(1, (strokeWidth / 2) * scale) * DRAWING_COSTS.coverPixel
  return passes * (scan + lines + paint)
}

/** Whether the pinned version fills `shape`: a shape with a background, or a line or freehand
 * stroke whose ends meet. */
function filled({ type, element, points }: Shape): boolean {
  const background = element.backgroundColor
  if (!background || background === TRANSPARENT || !FILLED.has(type)) return false
  if (!LINEAR.has(type) && type !== FREEDRAW) return true
  if (points.length < 3) return false
  const [first, last] = [points[0], points[points.length - 1]]
  return Math.hypot(first[0] - last[0], first[1] - last[1]) <= LOOP_DISTANCE
}

function shapeOf(element: Fields): Shape {
  const type = typeof element.type === "string" ? element.type : ""
  const points = Array.isArray(element.points) && (LINEAR.has(type) || type === FREEDRAW) ? (element.points as number[][]) : []
  const x = numberOf(element.x)
  const y = numberOf(element.y)
  if (points.length > 0) {
    const xs = points.map(([px]) => px)
    const ys = points.map(([, py]) => py)
    const [left, top] = [Math.min(...xs), Math.min(...ys)]
    return { type, element, points, left: x + left, top: y + top, width: Math.max(...xs) - left, height: Math.max(...ys) - top }
  }
  const width = numberOf(element.width)
  const height = numberOf(element.height)
  return { type, element, points, left: Math.min(x, x + width), top: Math.min(y, y + height), width: Math.abs(width), height: Math.abs(height) }
}

/** An area within the drawing's bounds: the boxes of its upright elements and the centres of the
 * rest, so the scale it gives is never below the one the picture draws at. */
function sceneBounds(shapes: readonly Shape[]): Frame {
  let [left, top, right, bottom] = [Infinity, Infinity, -Infinity, -Infinity]
  for (const { element, left: x, top: y, width, height } of shapes) {
    const upright = !numberOf(element.angle)
    const [x1, y1] = upright ? [x, y] : [x + width / 2, y + height / 2]
    const [x2, y2] = upright ? [x + width, y + height] : [x1, y1]
    left = Math.min(left, x1)
    top = Math.min(top, y1)
    right = Math.max(right, x2)
    bottom = Math.max(bottom, y2)
  }
  return right < left ? { x: 0, y: 0, width: 0, height: 0 } : { x: left, y: top, width: right - left, height: bottom - top }
}

/** The scale a picture of an area `width` by `height` scene units draws at: at most `enlarge`, with
 * each side at most `side` pixels and at most `pixels` in all once the pinned export rounds each
 * side and makes it at least one pixel. `side` must be at most `pixels`. */
export function pictureScale(width: number, height: number, pixels: number, side: number = DRAWING_LIMITS.pictureSide, enlarge: number = DRAWING_LIMITS.pictureScale): number {
  const sideAt = (length: number, scale: number) => Math.max(1, Math.round(length * scale))
  let scale = Math.min(enlarge, side / width, side / height, Math.sqrt(pixels / (width * height)))
  while (sideAt(width, scale) * sideAt(height, scale) > pixels) scale *= SHRINK
  return scale
}

/** The length of the path through `points`, measured along the axes, which is never shorter. */
function pathLength(points: readonly (readonly number[])[]): number {
  let length = 0
  for (let index = 1; index < points.length; index++)
    length += Math.abs(points[index][0] - points[index - 1][0]) + Math.abs(points[index][1] - points[index - 1][1])
  return length
}

function textLength(value: unknown): number {
  return typeof value === "string" ? value.length : 0
}

function numberOf(value: unknown): number {
  return typeof value === "number" ? value : 0
}

function isFields(value: unknown): value is Fields {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}
