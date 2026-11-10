import { clip, oneLine } from "@/lib/clip"

export const MARK_COLORS = {
  red: { label: "Red", fill: "#ef4444", ink: "#ffffff" },
  yellow: { label: "Yellow", fill: "#facc15", ink: "#111111" },
  green: { label: "Green", fill: "#22c55e", ink: "#111111" },
  blue: { label: "Blue", fill: "#3b82f6", ink: "#ffffff" }
} as const
export const MAX_MARKS = 100
export const MAX_PEN_POINTS = 2000
/** Image pixels a pen stroke moves before it records another point. */
export const MIN_PEN_STEP = 2
export const MAX_LABEL_CHARS = 200
/** The shortest drag, in image pixels, that draws an arrow or a rectangle. */
const MIN_DRAG = 4
/** Marks are sized in units of the image's long side, so they look the same on any image. */
const UNIT_FRACTION = 1 / 400
const MIN_UNIT_PX = 3
const HEAD_UNITS = 5
const MARKER_UNITS = 4
const FONT_UNITS = 5
const MAX_NAME_CHARS = 120
const MAX_ELEMENT_CHARS = 200
const MAX_ELEMENT_TEXT_CHARS = 80

export type MarkColor = keyof typeof MARK_COLORS
export type Point = { x: number; y: number }
export type Box = { x: number; y: number; width: number; height: number }
export type Mark = { color: MarkColor } & (
  | { kind: "arrow"; from: Point; to: Point }
  | ({ kind: "rect" } & Box)
  | { kind: "pen"; points: Point[] }
  | { kind: "text"; at: Point; text: string }
  | { kind: "marker"; at: Point; n: number }
)
export type Tool = Mark["kind"]
export type DragTool = Extract<Tool, "arrow" | "rect" | "pen">
/** An element of a screenshot, positioned in its image pixels. */
export type ShotElement = { tag: string; selector: string; text: string; box: Box }
export type ImageInfo = { name: string; width: number; height: number }

export function markSize(width: number, height: number) {
  const unit = Math.max(MIN_UNIT_PX, Math.max(width, height) * UNIT_FRACTION)
  return { stroke: unit, head: unit * HEAD_UNITS, marker: unit * MARKER_UNITS, font: unit * FONT_UNITS }
}

/** The two back corners of an arrowhead of length `head` at `to`. */
export function arrowHead(from: Point, to: Point, head: number): [Point, Point] {
  const angle = Math.atan2(to.y - from.y, to.x - from.x)
  const corner = (turn: number) => ({
    x: to.x - head * Math.cos(angle + turn),
    y: to.y - head * Math.sin(angle + turn)
  })
  return [corner(Math.PI / 6), corner(-Math.PI / 6)]
}

export function addPenPoint(points: Point[], point: Point): Point[] {
  const last = points.at(-1)
  if (points.length >= MAX_PEN_POINTS) return points
  if (last && Math.hypot(point.x - last.x, point.y - last.y) < MIN_PEN_STEP) return points
  return [...points, point]
}

export function beginMark(tool: DragTool, color: MarkColor, at: Point): Mark {
  switch (tool) {
    case "arrow":
      return { kind: "arrow", color, from: at, to: at }
    case "rect":
      return { kind: "rect", color, ...at, width: 0, height: 0 }
    case "pen":
      return { kind: "pen", color, points: [at] }
  }
}

/** `mark` as a drag that started at `from` now reaches `to`. */
export function extendMark(mark: Mark, from: Point, to: Point): Mark {
  switch (mark.kind) {
    case "arrow":
      return { ...mark, to }
    case "rect":
      return {
        ...mark,
        x: Math.min(from.x, to.x),
        y: Math.min(from.y, to.y),
        width: Math.abs(to.x - from.x),
        height: Math.abs(to.y - from.y)
      }
    case "pen":
      return { ...mark, points: addPenPoint(mark.points, to) }
    default:
      return mark
  }
}

/** Whether a finished drag drew enough to keep: a click alone draws no arrow or rectangle. */
export function drawn(mark: Mark): boolean {
  switch (mark.kind) {
    case "arrow":
      return Math.hypot(mark.to.x - mark.from.x, mark.to.y - mark.from.y) >= MIN_DRAG
    case "rect":
      return mark.width >= MIN_DRAG && mark.height >= MIN_DRAG
    default:
      return true
  }
}

export function nextMarker(list: Mark[]): number {
  return Math.max(0, ...list.map((mark) => (mark.kind === "marker" ? mark.n : 0))) + 1
}

/** The area a mark covers, or a point with no size for marks that point at one place. */
export function bounds(mark: Mark): Box {
  switch (mark.kind) {
    case "arrow":
      return { x: mark.to.x, y: mark.to.y, width: 0, height: 0 }
    case "rect":
      return { x: mark.x, y: mark.y, width: mark.width, height: mark.height }
    case "pen": {
      const xs = mark.points.map((point) => point.x)
      const ys = mark.points.map((point) => point.y)
      const [x, y] = [Math.min(...xs), Math.min(...ys)]
      return { x, y, width: Math.max(...xs) - x, height: Math.max(...ys) - y }
    }
    case "text":
    case "marker":
      return { ...mark.at, width: 0, height: 0 }
  }
}

function area(box: Box) {
  return box.width * box.height
}

function overlap(a: Box, b: Box) {
  const width = Math.min(a.x + a.width, b.x + b.width) - Math.max(a.x, b.x)
  const height = Math.min(a.y + a.height, b.y + b.height) - Math.max(a.y, b.y)
  return width > 0 && height > 0 ? width * height : 0
}

function contains(box: Box, point: Point) {
  return point.x >= box.x && point.x <= box.x + box.width && point.y >= box.y && point.y <= box.y + box.height
}

/** The element a point lies in, the smallest when they nest, or the element an area covers best. */
export function elementUnder(box: Box, elements: ShotElement[]): ShotElement | null {
  let best: ShotElement | null = null
  let bestScore = 0
  for (const element of elements) {
    const score = area(box)
      ? overlap(box, element.box) / (area(box) + area(element.box) - overlap(box, element.box))
      : contains(element.box, box)
        ? 1 / Math.max(1, area(element.box))
        : 0
    if (score > bestScore) {
      best = element
      bestScore = score
    }
  }
  return best
}

const at = (point: Point) => `(${Math.round(point.x)}, ${Math.round(point.y)})`
const size = (box: { width: number; height: number }) => `${Math.round(box.width)}×${Math.round(box.height)}`

function elementText({ tag, selector, text }: ShotElement) {
  const shown = oneLine(text, MAX_ELEMENT_TEXT_CHARS)
  return clip(
    [`<${oneLine(tag, MAX_ELEMENT_CHARS)}>`, oneLine(selector, MAX_ELEMENT_CHARS), shown && `"${shown}"`]
      .filter(Boolean)
      .join(" "),
    MAX_ELEMENT_CHARS
  )
}

function markText(mark: Mark): [string, string] {
  switch (mark.kind) {
    case "arrow":
      return [`arrow from ${at(mark.from)} to ${at(mark.to)}`, "pointing at"]
    case "rect":
      return [`rectangle ${size(mark)} at ${at(mark)}`, "around"]
    case "pen":
      return [`pen stroke within ${size(bounds(mark))} at ${at(bounds(mark))}`, "around"]
    case "text":
      return [`label "${oneLine(mark.text, MAX_LABEL_CHARS)}" at ${at(mark.at)}`, "on"]
    case "marker":
      return [`marker ${mark.n} at ${at(mark.at)}`, "on"]
  }
}

/** What the model reads about the marks on an image, in the image's pixels. Element text comes
 * from the page, and label text from the user, so both are flattened and clipped. */
export function describeMarks(list: Mark[], image: ImageInfo, elements: ShotElement[] = []): string {
  const lines = list.map((mark) => {
    const [text, relation] = markText(mark)
    const element = elementUnder(bounds(mark), elements)
    return `- ${mark.color} ${text}${element ? `, ${relation} ${elementText(element)}` : ""}`
  })
  return [
    `Marks the user drew on image "${oneLine(image.name, MAX_NAME_CHARS)}" (${size(image)} px), positions in its pixels from the top left:`,
    ...lines
  ].join("\n")
}
