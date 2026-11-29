import { fontFamilyOf, HELVETICA, visitCodePoints } from "./fonts"
import { freedrawOutline } from "./freedraw"
import type { ImageSize } from "./image-size"
import { DRAWING_COSTS, DRAWING_LIMITS } from "./limits"
import { boxOf, drawCounts, drawn, fontSizeOf, framed, isFields, kindOf, lineCount, numberOf, pointsOf, rightAngled, roughnessOf, strokeWidthOf, textOf, type Box, type Fields, type Point } from "./restore"

const OUTLINED: ReadonlySet<string> = new Set(["rectangle", "diamond", "ellipse", "iframe", "embeddable", "stickynote", "frame", "magicframe"])
const FILLED: ReadonlySet<string> = new Set(["rectangle", "diamond", "ellipse", "iframe", "embeddable", "line", "draw", "freedraw"])
const LINEAR: ReadonlySet<string> = new Set(["line", "draw", "arrow"])
/** The shapes rough.js draws as paths, and the points each is priced as: its corners sit a side
 * apart, which its element and outline prices cover, so the point prices how far rough.js moves
 * them. */
const SHAPES: ReadonlySet<string> = new Set(["rectangle", "diamond", "ellipse", "iframe", "embeddable"])
const SHAPE_VERTICES = 1
/** rough.js samples an ellipse `w` by `h` in `ceil(max(9, 9 / sqrt(200) * sqrt(2 * PI * sqrt((w * w + h * h) / 8))))`
 * steps, under `ELLIPSE_LEAST_STEPS - 1 + ELLIPSE_STEP_GROWTH * sqrt(sqrt(w * w + h * h))`. It draws
 * one pass of four points a step at roughness 0, else two of a point a step with three more each:
 * at most four points a step and four more. */
const ELLIPSE_LEAST_STEPS = 10
const ELLIPSE_STEP_GROWTH = 0.95
const ELLIPSE_POINTS_PER_STEP = 4
/** The shapes the pin draws through rough.js's `path` when they are rounded. `path` samples the
 * outline at a flatness of 1 and runs `simplify` over the samples, fill or not. */
const ROUNDED_PATHS: ReadonlySet<string> = new Set(["rectangle", "diamond", "iframe", "embeddable"])
/** The `strokeSharpness` older files write for a rounded element, which restore turns into a
 * `roundness` when the element has none. */
const LEGACY_ROUND = "round"
/** A measured envelope, not a proven bound: a rounded shape `w` by `h` samples fewer than
 * `s = ROUNDED_LEAST_SAMPLES + ROUNDED_SAMPLE_GROWTH * sqrt(w + h)` points, and `simplify` measures
 * fewer than `s * sqrt(s)` distances on them, since each split of a convex outline falls near its
 * middle. Over the pin's own outlines, a diamond's corners at `floor(w / 2) + 1` and
 * `floor(h / 2) + 1`, with sides from 0 to 100,000, sub-unit and very unequal ones included, each
 * roundness type with radii from 0 to 100,000, and roughness from 0 to 10, it sampled under 0.98 of
 * `s` and measured under 0.66 of `s * sqrt(s)`. */
const ROUNDED_LEAST_SAMPLES = 13
const ROUNDED_SAMPLE_GROWTH = 4
/** An elbow arrow's corners are at most 16 across, so `path` samples fewer than this many points
 * for each of its points. A staircase splits near one end each time, so `simplify` can measure
 * close to all `simplifyTests` of them. */
const ELBOW_SAMPLES_PER_POINT = 10
/** Each frame type and the name a picture gives a frame that names none. */
const FRAME_NAMES: ReadonlyMap<string, string> = new Map([["frame", "Frame"], ["magicframe", "AI Frame"]])
const FREEDRAW = "freedraw"
const TEXT = "text"
const IMAGE = "image"
const WEBP = "image/webp"
const ARROW = "arrow"
const IFRAME = "iframe"
const EMBEDDABLE = "embeddable"
const STICKY_NOTE = "stickynote"
const ELLIPSE = "ellipse"
const ELEMENT_COSTS: ReadonlyMap<string, number> = new Map(Object.entries(DRAWING_COSTS.element))
/** The fill patterns rough.js draws line by line, with the passes each takes. */
const PATTERN_PASSES: ReadonlyMap<string, number> = new Map([["hachure", 1], ["cross-hatch", 2], ["zigzag", 2]])
const DASH_PERIODS: ReadonlyMap<string, number> = new Map([["dashed", 16], ["dotted", 7.5]])
/** How much wider than its `strokeWidth` the pin strokes a dashed or dotted outline, in scene units. */
const DASHED_WIDENING = 0.5
const TRANSPARENT = "transparent"
/** rough.js spaces fill lines four stroke widths apart, and never closer than this. */
const GAP_PER_STROKE_WIDTH = 4
const MIN_GAP = 0.1
/** rough.js draws each outline and fill line twice. */
const STROKE_PASSES = 2
/** The edges of a rectangle, which the measured cost of a fill's scan assumes. */
const SCAN_EDGES = 4
/** Three times the square of what bounds the points rough.js samples per unit of a curve's length,
 * rounded up: see `curveSamples`. */
const CURVE_SPREAD = 5.7
/** How far rough.js moves each point of a path on each axis at roughness `r`, at most:
 * `r * spread * (1 + growth * r)` on each of the outline's two strokes, whichever way the pin draws
 * the path. A curve moves its points by spreads 1 and 1.5, an elbow arrow its corners' control
 * points by 2 and 2.3, and a straight segment its ends and control points by 2. A solid fill moves
 * each of its points by `FILL_OFFSET` at `r + FILL_ROUGHNESS_GAIN`: a curve's fill by that much, a
 * polygon's by `2 * r`, which is never more. */
const STROKE_OFFSETS: readonly Offset[] = [{ spread: 2, growth: 0.2 }, { spread: 2.3, growth: 0.22 }]
const FILL_OFFSET: Offset = { spread: 1, growth: 0.2 }
const FILL_ROUGHNESS_GAIN = 0.8
/** The square of how far apart the ends of a line or stroke are when the pinned version closes it and
 * fills it: 8, with room for the last bits its `Math.hypot` may get wrong, so the gate prices a fill
 * wherever the pin may draw one. */
const LOOP_DISTANCE_SQUARED = 64.000000000001
/** A freehand stroke is about this many stroke widths wide. */
const FREEDRAW_WIDTH = 5
/** How much `pictureScale` shrinks a scale at a time until the rounded picture fits. */
const SHRINK = 0.995
/** The margin the pinned export leaves on each side of a whole drawing, in scene units. */
const EXPORT_PADDING = 10
/** The labels a picture draws on an iframe's box, and on an embed's that has no link. */
const IFRAME_LABEL = "IFrame element"
const EMPTY_EMBED_LABEL = "Empty Web-Embed"
/** An embed's label is at least its box's width over this in font size. */
const EMBED_LABEL_SHRINK = 30
const FRAME_NAME_SIZE = 14
/** More than every code point, so a font's index times it plus a code point names one glyph. */
const CODE_POINTS = 0x110000
/** How often a picture restores its drawn elements: once to see what restore keeps, once in the
 * export. An editor restores the whole file once more. */
const PICTURE_RESTORES = 2
const BINDINGS = ["startBinding", "endBinding"]

/** What a share of a drawing's cost goes to, as a reason names it. */
export type WorkPart = "elements" | "points" | "text" | "fill patterns" | "dashed outlines" | "outlines" | "overlapping fills" | "images" | "arrow bindings" | "file size"

/** A drawing's estimated cost to draw, in microseconds, the part that costs the most, and the area
 * of the scene, margins included, whose picture it prices. */
export interface Work {
  total: number
  largest: WorkPart
  area: Frame
}

/** The bytes of a drawing's file that parsing it costs: those of its tokens outside its images' data
 * URLs, and its whitespace outside strings. */
export interface FileBytes {
  tokens: number
  whitespace: number
}

/** An area of the scene a picture frames. */
export interface Frame {
  x: number
  y: number
  width: number
  height: number
}

type Add = (part: WorkPart, cost: number) => void
type Offset = { spread: number; growth: number }

/** What drawing `elements` costs at the scale a picture of at most `pixels` draws them at, framed on
 * `frame` or else on the whole drawing, with `images` the pixels each drawn image decodes to and
 * `file` the bytes of the file that parsing it costs. A picture draws the elements restore
 * keeps, each as often as the renderer draws it. Restore still reads each element a picture does not
 * draw, and an editor restores the deleted ones too, copying the points of each path. The elements
 * must have passed `openDrawing`'s checks.
 *
 * The estimate checks its total before each drawn element, before each draw of a text, and once
 * the texts are drawn, and stops at the first check that finds it past `DRAWING_LIMITS.work`,
 * answering the total so far, so a drawing far past the bound costs little to refuse. No cost is
 * below 0, so the total only grows, and stopping gives the verdict the whole estimate would. */
export function drawingWork(elements: readonly Fields[], images: ReadonlyMap<string, { size: ImageSize }>, file: FileBytes, pixels: number, frame?: Frame): Work {
  const { counts, order, byId } = drawCounts(elements)
  const area = frame ?? padded(sceneBounds([...counts.keys()].filter((element) => !framed(element, byId))))
  const scale = pictureScale(area.width, area.height, pixels)
  const parts = new Map<WorkPart, number>([["elements", 0]])
  const add: Add = (part, cost) => parts.set(part, (parts.get(part) ?? 0) + cost)
  const past = () => !(totalOf(parts) <= DRAWING_LIMITS.work)
  const work = (): Work => ({ total: totalOf(parts), largest: [...parts].reduce((most, part) => (part[1] > most[1] ? part : most))[0], area })
  const decoded = new Set<string>()
  let covered = 0
  for (const [element, draws] of counts) {
    if (past()) return work()
    elementWork(element, scale, pixels, (part, cost) => add(part, cost * draws))
    if (kindOf(element) !== IMAGE || draws === 0) continue
    const { width, height } = boxOf(element)
    covered += width * height * scale * scale * draws
    const fileId = element.fileId
    if (typeof fileId !== "string" || decoded.has(fileId)) continue
    decoded.add(fileId)
    const image = images.get(fileId)
    if (image) add("images", imageWork(image.size))
  }
  add("images", Math.min(covered, pixels) * DRAWING_COSTS.imageCoverPixel)
  const text = parts.get("text") ?? 0
  const glyphs = glyphWork(order, scale, (sum) => {
    parts.set("text", text + sum)
    return !past()
  })
  parts.set("text", text + glyphs)
  if (past()) return work()
  const undrawn = elements.filter((element) => !drawn(element))
  add("points", undrawn.reduce((sum, element) => sum + pathPoints(element), 0) * DRAWING_COSTS.restorePoint)
  const opening = restoreWork(elements)
  const picturing = restoreWork(elements.filter((element) => !element.isDeleted))
  add("arrow bindings", opening.bindings + PICTURE_RESTORES * picturing.bindings)
  const longestIndex = elements.reduce((longest, element) => Math.max(longest, typeof element.index === "string" ? element.index.length : 0), 0)
  add("elements", opening.routes + undrawn.length * DRAWING_COSTS.undrawn + elements.length * longestIndex * DRAWING_COSTS.indexCharacter)
  add("file size", file.tokens * DRAWING_COSTS.fileByte + file.whitespace * DRAWING_COSTS.whitespaceByte)
  return work()
}

/** An estimate's total: the cost of any picture, then each part in the order it was first added. */
function totalOf(parts: ReadonlyMap<WorkPart, number>): number {
  let total = DRAWING_COSTS.picture
  for (const cost of parts.values()) total += cost
  return total
}

/** What drawing `element` once costs, added part by part. */
function elementWork(element: Fields, scale: number, pixels: number, add: Add): void {
  const type = kindOf(element)
  const box = boxOf(element)
  const { width, height, points } = box
  const strokeWidth = strokeWidthOf(element)
  const length = LINEAR.has(type) || type === FREEDRAW ? pathLength(points) : OUTLINED.has(type) ? 2 * (width + height) : 0
  add("elements", ELEMENT_COSTS.get(type) ?? 0)
  const vertices = LINEAR.has(type) || type === FREEDRAW ? points.length : SHAPES.has(type) ? SHAPE_VERTICES : 0
  if (LINEAR.has(type)) add("points", points.length * (DRAWING_COSTS.linearPoint + length * scale * DRAWING_COSTS.linearCrossing))
  if (type === FREEDRAW) {
    const outline = freedrawOutline(element)
    const outlinePixels = 2 * length * scale
    add("points", points.length * DRAWING_COSTS.freedrawPoint + outline.measures * DRAWING_COSTS.tailMeasure + (closed(points) ? simplifyTests(points.length) * DRAWING_COSTS.simplifyTest : 0))
    add("outlines", outline.points * DRAWING_COSTS.outlinePoint + outline.points * outline.points * DRAWING_COSTS.outlineSquared + outline.points * outlinePixels * DRAWING_COSTS.outlineCrossing + outlinePixels * DRAWING_COSTS.freedrawPixel)
    add("overlapping fills", length * scale * Math.max(1, FREEDRAW_WIDTH * strokeWidth * scale) * DRAWING_COSTS.coverPixel)
  } else if (length > 0 || vertices > 0) {
    const drawn = STROKE_PASSES * length * scale
    const vertex = strokeWidth * scale * DRAWING_COSTS.strokePoint + strokeOffset(roughnessOf(element)) * scale * DRAWING_COSTS.roughOffset
    add("outlines", drawn * DRAWING_COSTS.strokePixel + drawn * Math.max(1, strokeWidth * scale) * DRAWING_COSTS.coverPixel + vertices * vertex)
    const period = typeof element.strokeStyle === "string" ? DASH_PERIODS.get(element.strokeStyle) : undefined
    if (period !== undefined) add("dashed outlines", (length / (period + strokeWidth)) * DRAWING_COSTS.dash)
    const stroked = period === undefined ? strokeWidth : strokeWidth + DASHED_WIDENING
    if (type === ELLIPSE && stroked * (scale * DRAWING_LIMITS.scaleSlack) >= 1) add("outlines", ellipsePoints(width, height) * DRAWING_COSTS.ellipsePoint)
  }
  const tests = pathTests(type, element, width, height, points.length)
  if (tests > 0) add("outlines", tests * DRAWING_COSTS.simplifyTest)
  const text = drawnText(element)
  if (text !== null) add("text", textWork(text.text, text.size, scale, pixels) + (FRAME_NAMES.has(type) ? text.text.length ** 2 * DRAWING_COSTS.frameNameSquared : 0))
  if (type === IMAGE) add("overlapping fills", width * height * scale * scale * DRAWING_COSTS.coverPixel)
  if (type === STICKY_NOTE) add("overlapping fills", width * height * scale * scale * DRAWING_COSTS.stickyNotePixel)
  if (filled(type, element, points)) {
    add("overlapping fills", width * height * scale * scale * DRAWING_COSTS.coverPixel)
    const curve = type === FREEDRAW || LINEAR.has(type)
    const passes = typeof element.fillStyle === "string" ? PATTERN_PASSES.get(element.fillStyle) : undefined
    if (passes === undefined) {
      add("overlapping fills", vertices * length * scale * DRAWING_COSTS.fillCrossing + vertices * fillOffset(roughnessOf(element)) * scale * DRAWING_COSTS.roughOffset)
      if (type === ELLIPSE) add("overlapping fills", ellipsePoints(width, height) * DRAWING_COSTS.ellipseFillPoint)
    } else {
      const edges = curve ? curveSamples(points.length, length) : points.length
      if (curve) add("fill patterns", simplifyTests(edges) * DRAWING_COSTS.simplifyTest)
      add("fill patterns", patternCost(box, edges, strokeWidth, passes, scale))
    }
  }
}

/** How far rough.js moves a point of a path's outline on each axis at `roughness`, at most, summed
 * over the outline's strokes. It moves every point by as much, however short the steps between
 * them, so the path swings out and back that far at each point. */
function strokeOffset(roughness: number): number {
  return STROKE_OFFSETS.reduce((sum, offset) => sum + offsetAt(roughness, offset), 0)
}

/** How far rough.js moves a point of a path's solid fill on each axis at `roughness`, at most: the
 * fill draws rougher, and not at all rough at 0. */
function fillOffset(roughness: number): number {
  return roughness === 0 ? 0 : offsetAt(roughness + FILL_ROUGHNESS_GAIN, FILL_OFFSET)
}

function offsetAt(roughness: number, { spread, growth }: Offset): number {
  return roughness * spread * (1 + growth * roughness)
}

/** The most points rough.js samples on the outline of an ellipse `width` by `height`. */
function ellipsePoints(width: number, height: number): number {
  return ELLIPSE_POINTS_PER_STEP * (ELLIPSE_LEAST_STEPS + ELLIPSE_STEP_GROWTH * Math.sqrt(Math.sqrt(width * width + height * height)))
}

/** The most distances `simplify` measures on the points rough.js's `path` samples on `element`: an
 * elbow arrow of `count` points or a rounded shape `width` by `height`. */
function pathTests(type: string, element: Fields, width: number, height: number, count: number): number {
  if (type === ARROW && element.elbowed) return simplifyTests(ELBOW_SAMPLES_PER_POINT * count)
  if (!ROUNDED_PATHS.has(type) || !(element.roundness || element.strokeSharpness === LEGACY_ROUND)) return 0
  const samples = ROUNDED_LEAST_SAMPLES + ROUNDED_SAMPLE_GROWTH * Math.sqrt(width + height)
  return samples * Math.sqrt(samples)
}

/** The most points rough.js samples on the curve through `count` points, a path `length` long along
 * the axes, before it simplifies them for the fill pattern. It halves each Bezier segment of the
 * curve until each piece's flatness is under 10. A split need not divide one piece's flatness by
 * 16, but on each axis a piece spanning `h` of the segment's parameter strays at most `h * h` times
 * half the segment's largest second derivative, so its flatness is at most `2.25 * s * s * h ** 4`,
 * where `s` is the path's length along the segment's chord and its neighbours'. So the halving
 * stops by the depth where that bound is under 10, and a segment adds at most one point, or twice
 * the fourth root of `2.25 * s * s` over 10, which is under `sqrt(CURVE_SPREAD / 3 * s + 1)`.
 * Whichever points a freehand stroke's simplify keeps, the `s` add up to at most three times
 * `length` over at most `count - 1` segments, and the square root is concave. */
function curveSamples(count: number, length: number): number {
  return 1 + Math.sqrt((count - 1) * (CURVE_SPREAD * length + (count - 1)))
}

/** What a picture's work with an image costs: it reads the file in the gate, in its own check, and
 * in the export, and decodes it in the check and the export. Browsers decode an animation's first
 * frame alone, and Chromium finds each frame of an animated WebP by walking the frames before it. */
function imageWork({ type, width, height, bytes, frames, scans, inflated, interlaced }: ImageSize): number {
  const pixels = width * height
  const { file, byte, pixel } = DRAWING_COSTS.image[type]
  const walk = type === WEBP ? frames ** 2 * DRAWING_COSTS.webpFrameSquared : 0
  return file + bytes * byte + pixels * (interlaced ? DRAWING_COSTS.interlacedPixel : pixel) + inflated * DRAWING_COSTS.inflatedByte + scans * (DRAWING_COSTS.scan + pixels * DRAWING_COSTS.scanPixel) + frames * DRAWING_COSTS.frame + walk
}

/** The text `element` draws, with the family and size of its font: a text's own, a frame's name, or
 * the label the box of an iframe or embed draws. */
function drawnText(element: Fields): { text: string; family: unknown; size: number } | null {
  const type = kindOf(element)
  if (type === TEXT) return { text: textOf(element), family: fontFamilyOf(element), size: fontSizeOf(element) }
  const frameName = FRAME_NAMES.get(type)
  if (frameName !== undefined) return { text: typeof element.name === "string" ? element.name : frameName, family: HELVETICA, size: FRAME_NAME_SIZE }
  const { width, height } = boxOf(element)
  if ((type !== IFRAME && type !== EMBEDDABLE) || !(width > 0 && height > 0)) return null
  const label = type === IFRAME ? IFRAME_LABEL : typeof element.link === "string" && element.link !== "" ? element.link : EMPTY_EMBED_LABEL
  return { text: label, family: HELVETICA, size: Math.max(Math.min(width / 2, width / label.length), width / EMBED_LABEL_SHRINK) }
}

/** What drawing `text` at `fontSize` costs: each line is drawn on its own, and each character is
 * priced as a glyph covering its font size squared, up to the whole picture. */
function textWork(text: string, fontSize: number, scale: number, pixels: number): number {
  const glyph = Math.min((fontSize * scale) ** 2, pixels)
  return lineCount(text) * DRAWING_COSTS.textLine + text.length * (DRAWING_COSTS.character + glyph * DRAWING_COSTS.glyphPixel)
}

/** What the fonts and glyphs of the texts `order` draws cost. A font, a family at a size, costs
 * `newFont` the first time a text draws in it. A code point costs each time a text draws it, and more
 * the first time each font draws it, by whether the fonts the web UI serves for the family hold it.
 * Each of these grows with the font's size in pixels. Before each draw, `within` answers whether the
 * estimate with the cost so far is still within its bound, and the walk stops at the first no. */
function glyphWork(order: readonly Fields[], scale: number, within: (work: number) => boolean): number {
  const fonts = new Map<unknown, Map<number, number>>()
  const drawnGlyphs = new Set<number>()
  let fontCount = 0
  let work = 0
  for (const element of order) {
    const text = drawnText(element)
    if (text === null) continue
    if (!within(work)) break
    const sizes = fonts.get(text.family) ?? new Map<number, number>()
    fonts.set(text.family, sizes)
    const known = sizes.get(text.size)
    const font = known ?? fontCount++
    if (known === undefined) {
      sizes.set(text.size, font)
      work += DRAWING_COSTS.newFont
    }
    const px = text.size * scale
    const servedFirst = atPixels(DRAWING_COSTS.servedGlyph, px)
    const unservedFirst = atPixels(DRAWING_COSTS.unservedGlyph, px)
    const servedDraw = atPixels(DRAWING_COSTS.servedCharacter, px)
    const unservedDraw = atPixels(DRAWING_COSTS.unservedCharacter, px)
    visitCodePoints(text.text, text.family, (code, served) => {
      work += served ? servedDraw : unservedDraw
      const glyph = font * CODE_POINTS + code
      if (drawnGlyphs.has(glyph)) return
      drawnGlyphs.add(glyph)
      work += served ? servedFirst : unservedFirst
    })
  }
  return work
}

/** What a cost that grows with a font's size comes to at `px` pixels: a least, and above it a cost
 * per pixel, up to a most. */
function atPixels({ least, pixel, most }: { least: number; pixel: number; most: number }, px: number): number {
  return Math.min(most, Math.max(least, px * pixel))
}

/** What restoring `elements` once costs: each binding of the schema 0.18.1 and older writes is
 * rewritten by testing the arrow's end against the element it names, point by point, and an editor
 * opening the file routes each elbow arrow whose points are not at right angles again. An id names
 * the element of the most points that holds it. */
function restoreWork(elements: readonly Fields[]): { bindings: number; routes: number } {
  const points = new Map<string, number>()
  for (const { id, points: held } of elements)
    if (typeof id === "string") points.set(id, Math.max(points.get(id) ?? 0, Array.isArray(held) ? held.length : 0))
  let bindings = 0
  let routes = 0
  for (const element of elements) {
    if (kindOf(element) !== ARROW) continue
    if (element.elbowed) {
      if (!rightAngled(pointsOf(element))) routes += DRAWING_COSTS.elbowRoute
      continue
    }
    for (const key of BINDINGS) {
      const binding = element[key]
      if (!isFields(binding) || binding.mode || typeof binding.elementId !== "string") continue
      const target = points.get(binding.elementId)
      if (target !== undefined) bindings += DRAWING_COSTS.bindingRepair + Math.max(1, target) * DRAWING_COSTS.bindingPoint
    }
  }
  return { bindings, routes }
}

/** How many points restore copies for `element`: those of a path, and none for anything else. */
function pathPoints(element: Fields): number {
  const type = kindOf(element)
  return LINEAR.has(type) || type === FREEDRAW ? pointsOf(element).length : 0
}

/** What a fill pattern costs: rough.js scans the shape a scene unit at a time, a step per gap when
 * the gap is under one, testing each of its `edges`, then draws a line per gap. */
function patternCost({ width, height }: Box, edges: number, strokeWidth: number, passes: number, scale: number): number {
  const gap = Math.max(GAP_PER_STROKE_WIDTH * strokeWidth, MIN_GAP)
  const extent = width + height
  const scan = extent * Math.max(1, 1 / gap) * (Math.max(SCAN_EDGES, edges) / SCAN_EDGES) * DRAWING_COSTS.fillScan
  const lines = (extent / gap) * DRAWING_COSTS.fillLine
  const drawn = STROKE_PASSES * ((width * height) / gap) * scale
  const paint = drawn * DRAWING_COSTS.strokePixel + drawn * Math.max(1, (strokeWidth / 2) * scale) * DRAWING_COSTS.coverPixel
  return passes * (scan + lines + paint)
}

/** Whether the pinned version may fill an element: a shape with a background, a line or freehand
 * stroke whose ends meet, or any iframe or embed: the export fills an iframe whose background is
 * transparent, and an embed whose background and stroke both are. */
function filled(type: string, element: Fields, points: readonly Point[]): boolean {
  if (type === IFRAME || type === EMBEDDABLE) return true
  const background = element.backgroundColor
  if (!background || background === TRANSPARENT || !FILLED.has(type)) return false
  return (!LINEAR.has(type) && type !== FREEDRAW) || closed(points)
}

/** Whether the pinned version takes a path of `points` as a loop: 3 points or more whose ends meet. */
function closed(points: readonly Point[]): boolean {
  if (points.length < 3) return false
  const [first, last] = [points[0], points[points.length - 1]]
  const [across, down] = [first[0] - last[0], first[1] - last[1]]
  return across * across + down * down <= LOOP_DISTANCE_SQUARED
}

/** The most distances the pinned Douglas-Peucker `simplify` measures on `count` points. Each call
 * measures every point between its ends, then splits at one of them into two calls that share it,
 * so the calls measure fewer than `count * (count - 1) / 2` in all. */
function simplifyTests(count: number): number {
  return (count * (count - 1)) / 2
}

/** An area within the bounds the export gives `elements`: the boxes of the upright ones and the
 * centres of the rest, so the scale it gives is never below the one the picture draws at. */
function sceneBounds(elements: readonly Fields[]): Frame {
  let [left, top, right, bottom] = [Infinity, Infinity, -Infinity, -Infinity]
  for (const element of elements) {
    const { left: x, top: y, width, height } = boxOf(element)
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

function padded({ x, y, width, height }: Frame): Frame {
  return { x: x - EXPORT_PADDING, y: y - EXPORT_PADDING, width: width + 2 * EXPORT_PADDING, height: height + 2 * EXPORT_PADDING }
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
function pathLength(points: readonly Point[]): number {
  let length = 0
  for (let index = 1; index < points.length; index++)
    length += Math.abs(points[index][0] - points[index - 1][0]) + Math.abs(points[index][1] - points[index - 1][1])
  return length
}
