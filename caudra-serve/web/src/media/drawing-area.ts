import type { ExcalidrawElement, ExcalidrawTextElement, FontFamilyValues } from "@excalidraw/excalidraw/element/types"

import { lineCount } from "@/drawing/restore"
import type { Frame } from "@/drawing/work"

type Excalidraw = typeof import("@excalidraw/excalidraw")
type ElementsMap = NonNullable<Parameters<Excalidraw["getCommonBounds"]>[1]>
type Measure = Pick<Excalidraw, "convertToExcalidrawElements">
type Size = Readonly<{ width: number; height: number }>
type FrameElement = Extract<ExcalidrawElement, { type: keyof typeof DEFAULT_FRAME_NAMES }>

/** The margin the pinned export leaves around a whole drawing, in scene units. */
const EXPORT_PADDING = 10
/** The margin the pinned editor's canvas of an element leaves around its box, in scene units at a
 * device pixel ratio of 1 (`getCanvasPadding`): more for an arrow with an end arrowhead,
 * `TEXT_PADDING` font sizes for a text, and this many stroke widths for a freehand stroke. An image
 * draws nothing past its box. */
const CANVAS_PADDING = 20
const ARROWHEAD_PADDING = 40
const FREEDRAW_PADDING = 12
/** How far a text's glyphs reach past the package's measure of its lines, in font sizes: the
 * editor's own canvas margin for a text, which holds them at a device pixel ratio of 1. */
const TEXT_PADDING = 0.5
/** The most font sizes from ascender to descender of any font the pinned package draws text in
 * (Nunito's 1.364). It centres that span on each line, so it passes a line shorter than it by half
 * the difference above and below. */
const LINE_SPAN = 1.4
/** A family the package lists no font for. The editor paints a text of no family, which restore
 * keeps, in the fallback font it paints such a family in, while the package measures one of no
 * family in Excalifont. */
const UNLISTED_FAMILY = -1 as FontFamilyValues
/** How far the pinned package's ink can reach past the box `commonBounds` measures of an element,
 * in scene units, as fitted to its own shapes and checked on 400,000 random shapes, lines, arrows
 * and freehand strokes, with stroke widths to 100 and roughness to 10, none of which inked past it.
 * A stroke reaches half its width past its line, and a dashed one is drawn `dashWidening` wider.
 * A roughness `r` above 0 strays as `r + leastRoughness`: per unit of that, rough.js bends a line by
 * up to `bend`, or `bendShare` of the box's diagonal once that is longer, and its ends and control
 * points stray up to `stray` further. A fill strays `fillStray` further per unit, growing by a fifth
 * of a unit per unit, and its pattern's lines pass the shape by `hatch` of their gap of `hatchGap`
 * stroke widths, at least 1, plus `hatchSlack`, a quarter stroke width, and for a zigzag `zigzag`
 * stroke widths more. A shape's outline passes its box by `edge` more. A curve through points
 * passes them by up to `overshoot` of their spread; an ellipse's by that and 2 `r`, never more than
 * (1 + `r`²)² / 2, then `ellipseSlack`, and a rough one bulges by `ellipseBulge` of its spread where
 * it starts. An elbow arrow's line strays twice as far, and an arrowhead reaches `arrowhead` and a
 * stroke width past its line. A freehand outline reaches `outline` stroke widths past its points,
 * the package's widest stroke radius, plus `outlineSlack`. */
const SKETCH = {
  dashWidening: 0.5,
  leastRoughness: 0.8,
  bend: 2.29,
  bendShare: 0.004,
  stray: 3,
  fillStray: 3,
  hatch: 0.76,
  hatchGap: 4,
  hatchSlack: 0.4,
  zigzag: 1.52,
  overshoot: 1 / 6,
  ellipseBulge: 1 / 120,
  ellipseSlack: 1.3,
  edge: 1.5,
  arrowhead: 33,
  outline: 4.25,
  outlineSlack: 13,
}
/** Where the pinned export writes a frame's name: this far above the frame, in lines of this height. */
const FRAME_NAME_OFFSET = 3
const FRAME_NAME_SIZE = 14
const FRAME_NAME_LINE = FRAME_NAME_SIZE * 1.25
const DEFAULT_FRAME_NAMES = { frame: "Frame", magicframe: "AI Frame" } as const
const FRAMES: ReadonlySet<string> = new Set(Object.keys(DEFAULT_FRAME_NAMES))
const LINEAR: ReadonlySet<string> = new Set(["line", "arrow"])
const NO_ELEMENTS = new Map() as unknown as ElementsMap
const TRANSPARENT = "transparent"
const SOLID = "solid"
const ZIGZAG = "zigzag"

/** The area of the scene that holds what the pinned editor shows of `elements`, as restore keeps
 * them with none deleted, measured with the package's `getCommonBounds`. The editor draws each
 * element on a canvas of its own: its box and a margin around it, turned as the element turns. A
 * frame draws unturned, with its name above it, and clips what is in it but arrows and their labels.
 * Each margin is at least the export's own, so the area also holds the one the export would frame.
 * The package measures each text's lines in its fonts, which must have loaded. */
export function shownArea(elements: readonly ExcalidrawElement[], { getCommonBounds, convertToExcalidrawElements }: Pick<Excalidraw, "getCommonBounds"> & Measure): Frame {
  const byId = new Map(elements.map((element) => [element.id, element]))
  const measured = measuredTexts(elements, convertToExcalidrawElements)
  let [left, top, right, bottom] = [Infinity, Infinity, -Infinity, -Infinity]
  const hold = (x1: number, y1: number, x2: number, y2: number, margin: number) => {
    left = Math.min(left, x1 - margin, x2 - margin)
    top = Math.min(top, y1 - margin, y2 - margin)
    right = Math.max(right, x1 + margin, x2 + margin)
    bottom = Math.max(bottom, y1 + margin, y2 + margin)
  }
  for (const element of elements) {
    const { x, y, width, height, angle } = element
    if (element.type === "frame" || element.type === "magicframe") {
      const nameLines = lineCount(frameName(element))
      hold(x, y, x + width, y + height, EXPORT_PADDING)
      hold(x, y - FRAME_NAME_OFFSET, x + width, y - FRAME_NAME_OFFSET - nameLines * FRAME_NAME_LINE, EXPORT_PADDING)
      continue
    }
    if (clipped(element, byId)) continue
    const [x1, y1, x2, y2] = getCommonBounds([{ ...element, angle: 0 } as ExcalidrawElement], LINEAR.has(element.type) ? NO_ELEMENTS : (byId as unknown as ElementsMap))
    const margin = Math.max(element.type === "text" ? textReach(element, measured.get(element)) : reach(element), EXPORT_PADDING)
    const [halfWidth, halfHeight] = [(x2 - x1) / 2 + margin, (y2 - y1) / 2 + margin]
    const [cos, sin] = [Math.abs(Math.cos(angle)), Math.abs(Math.sin(angle))]
    const [turnedX, turnedY] = [halfWidth * cos + halfHeight * sin, halfWidth * sin + halfHeight * cos]
    const [centreX, centreY] = [(x1 + x2) / 2, (y1 + y2) / 2]
    hold(centreX - turnedX, centreY - turnedY, centreX + turnedX, centreY + turnedY, 0)
  }
  return { x: left, y: top, width: right - left, height: bottom - top }
}

/** The size the package measures each text's lines at, which the editor draws in full: it fills each
 * line with no width to fit it to. */
function measuredTexts(elements: readonly ExcalidrawElement[], convertToExcalidrawElements: Measure["convertToExcalidrawElements"]): Map<ExcalidrawElement, Size> {
  const texts = elements.filter((element): element is ExcalidrawTextElement => element.type === "text")
  const sizes = convertToExcalidrawElements(texts.map(({ text, fontFamily, fontSize, lineHeight }) => ({ type: "text", x: 0, y: 0, text, fontFamily: fontFamily || UNLISTED_FAMILY, fontSize, lineHeight })))
  return new Map(texts.map((text, index) => [text, sizes[index]]))
}

/** How many of `elements`' frames the pinned export draws with their names cut short. It writes a
 * name in Helvetica at 14 units and cuts one whose widest line, as the package's
 * `convertToExcalidrawElements` measures a text, is wider than its frame, while the editor shows
 * more of the name as it zooms in. */
export function cutFrameNames(elements: readonly ExcalidrawElement[], { convertToExcalidrawElements, FONT_FAMILY }: Pick<Excalidraw, "convertToExcalidrawElements" | "FONT_FAMILY">): number {
  const frames = elements.filter((element): element is FrameElement => FRAMES.has(element.type) && frameName(element as FrameElement) !== "")
  if (frames.length === 0) return 0
  const names = convertToExcalidrawElements(frames.map((frame) => ({ type: "text", x: 0, y: 0, text: frameName(frame), fontFamily: FONT_FAMILY.Helvetica, fontSize: FRAME_NAME_SIZE })))
  return frames.filter(({ width }, index) => names[index].width > width).length
}

function frameName(frame: FrameElement): string {
  return frame.name ?? DEFAULT_FRAME_NAMES[frame.type]
}

/** Whether the pinned renderer clips `element` to the frame it is in, whose area then holds it: a
 * frame clips what is in it but arrows, and a label draws with its container's clip. */
function clipped(element: ExcalidrawElement, byId: ReadonlyMap<string, ExcalidrawElement>): boolean {
  if (!inFrame(element, byId)) return false
  const drawnWith = (element.type === "text" && element.containerId && byId.get(element.containerId)) || element
  return drawnWith.type !== "arrow" && inFrame(drawnWith, byId)
}

function inFrame({ frameId }: ExcalidrawElement, byId: ReadonlyMap<string, ExcalidrawElement>): boolean {
  return frameId !== null && FRAMES.has(byId.get(frameId)?.type ?? "")
}

/** How far past its box the editor shows what a text draws: the margin its canvas keeps, which
 * holds more of the scene as the device pixel ratio falls below 1, holds at most its glyphs, which
 * reach `TEXT_PADDING` past the lines `measured` gives, and past them by half of how much `LINE_SPAN`
 * passes the text's line height. Lines wider or taller than the box pass it by as much on the side
 * its alignment sends them to. */
function textReach(text: ExcalidrawTextElement, measured: Size = text): number {
  const spread = Math.max(0, LINE_SPAN - text.lineHeight) / 2
  return text.fontSize * (TEXT_PADDING + spread) + Math.max(0, measured.width - text.width, measured.height - text.height)
}

/** How far past its box the editor shows what `element` draws. Its canvas keeps a margin of
 * `canvasPadding` device pixels, which holds more of the scene as the device pixel ratio falls below
 * 1, up to all the ink the element draws. */
function reach(element: ExcalidrawElement): number {
  return Math.max(canvasPadding(element), inkReach(element))
}

function canvasPadding(element: ExcalidrawElement): number {
  switch (element.type) {
    case "image":
      return 0
    case "freedraw":
      return element.strokeWidth * FREEDRAW_PADDING
    case "arrow":
      return element.endArrowhead ? ARROWHEAD_PADDING : CANVAS_PADDING
    default:
      return CANVAS_PADDING
  }
}

/** How far past its box the pinned package can ink `element`, as `SKETCH` bounds it. An image draws
 * within its box. */
function inkReach(element: ExcalidrawElement): number {
  if (element.type === "image") return 0
  const { strokeWidth, roughness, width, height } = element
  const extent = Math.max(width, height)
  const stroke = (strokeWidth + SKETCH.dashWidening) / 2
  const rough = roughness > 0 ? roughness + SKETCH.leastRoughness : 0
  const stray = rough * (Math.max(SKETCH.bend, SKETCH.bendShare * Math.hypot(width, height)) + SKETCH.stray)
  const filled = element.backgroundColor !== TRANSPARENT
  const gap = Math.max(SKETCH.hatchGap * strokeWidth, 1)
  const pattern = filled && element.fillStyle !== SOLID ? SKETCH.hatch * gap + SKETCH.hatchSlack + strokeWidth / 4 + (element.fillStyle === ZIGZAG ? SKETCH.zigzag * strokeWidth : 0) : 0
  const fill = filled ? stray + SKETCH.fillStray * rough * (1 + rough / 5) + pattern : 0
  switch (element.type) {
    case "freedraw":
      return Math.max(SKETCH.outline * strokeWidth + SKETCH.outlineSlack, filled ? SKETCH.overshoot * extent + fill : 0)
    case "line":
      return Math.max(stroke, fill)
    case "arrow":
      return Math.max(stroke + ("elbowed" in element && element.elbowed ? 2 * stray : 0), fill, element.startArrowhead || element.endArrowhead ? SKETCH.arrowhead + strokeWidth : 0)
    case "ellipse": {
      const bulge = (roughness > 0 ? SKETCH.ellipseBulge * extent : 0) + Math.min(SKETCH.overshoot * extent + 2 * roughness, (1 + roughness ** 2) ** 2 / 2) + SKETCH.ellipseSlack
      return stray + Math.max(stroke, pattern) + SKETCH.edge + bulge
    }
    default:
      return stray + Math.max(stroke, pattern) + SKETCH.edge
  }
}
