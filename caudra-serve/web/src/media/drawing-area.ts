import type { ExcalidrawElement } from "@excalidraw/excalidraw/element/types"

import { lineCount } from "@/drawing/restore"
import type { Frame } from "@/drawing/work"

type CommonBounds = typeof import("@excalidraw/excalidraw").getCommonBounds
type ElementsMap = NonNullable<Parameters<CommonBounds>[1]>

/** The margin the pinned export leaves around a whole drawing, in scene units. */
const EXPORT_PADDING = 10
/** The margin the pinned editor's canvas of an element leaves around its box, in scene units at a
 * device pixel ratio of 1 (`getCanvasPadding`): more for an arrow with an end arrowhead, half the
 * font size for a text, and this many stroke widths for a freehand stroke. An image draws nothing
 * past its box. */
const CANVAS_PADDING = 20
const ARROWHEAD_PADDING = 40
const FREEDRAW_PADDING = 12
/** Where the pinned export writes a frame's name: this far above the frame, in lines of this height. */
const FRAME_NAME_OFFSET = 3
const FRAME_NAME_LINE = 14 * 1.25
const DEFAULT_FRAME_NAMES = { frame: "Frame", magicframe: "AI Frame" } as const
const FRAMES: ReadonlySet<string> = new Set(Object.keys(DEFAULT_FRAME_NAMES))
const LINEAR: ReadonlySet<string> = new Set(["line", "arrow"])
const NO_ELEMENTS = new Map() as unknown as ElementsMap

/** The area of the scene that holds what the pinned editor shows of `elements`, as restore keeps
 * them with none deleted, measured with the package's `commonBounds`. The editor draws each element
 * on a canvas of its own: its box and a margin around it, turned as the element turns. A frame draws
 * unturned, with its name above it, and clips what is in it but arrows and their labels. Each
 * margin is at least the export's own, so the area also holds the one the export would frame. */
export function shownArea(elements: readonly ExcalidrawElement[], commonBounds: CommonBounds): Frame {
  const byId = new Map(elements.map((element) => [element.id, element]))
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
      const nameLines = lineCount(element.name ?? DEFAULT_FRAME_NAMES[element.type])
      hold(x, y, x + width, y + height, EXPORT_PADDING)
      hold(x, y - FRAME_NAME_OFFSET, x + width, y - FRAME_NAME_OFFSET - nameLines * FRAME_NAME_LINE, EXPORT_PADDING)
      continue
    }
    if (clipped(element, byId)) continue
    const [x1, y1, x2, y2] = commonBounds([{ ...element, angle: 0 } as ExcalidrawElement], LINEAR.has(element.type) ? NO_ELEMENTS : (byId as unknown as ElementsMap))
    const margin = Math.max(reach(element), EXPORT_PADDING)
    const [halfWidth, halfHeight] = [(x2 - x1) / 2 + margin, (y2 - y1) / 2 + margin]
    const [cos, sin] = [Math.abs(Math.cos(angle)), Math.abs(Math.sin(angle))]
    const [turnedX, turnedY] = [halfWidth * cos + halfHeight * sin, halfWidth * sin + halfHeight * cos]
    const [centreX, centreY] = [(x1 + x2) / 2, (y1 + y2) / 2]
    hold(centreX - turnedX, centreY - turnedY, centreX + turnedX, centreY + turnedY, 0)
  }
  return { x: left, y: top, width: right - left, height: bottom - top }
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

/** How far past its box the editor shows what `element` draws. */
function reach(element: ExcalidrawElement): number {
  switch (element.type) {
    case "image":
      return 0
    case "freedraw":
      return element.strokeWidth * FREEDRAW_PADDING
    case "text":
      return element.fontSize / 2
    case "arrow":
      return element.endArrowhead ? ARROWHEAD_PADDING : CANVAS_PADDING
    default:
      return CANVAS_PADDING
  }
}
