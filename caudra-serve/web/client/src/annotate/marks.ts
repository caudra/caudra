import { clip, oneLine } from "@/lib/clip"

export const MARK_COLORS = {
  red: { label: "Red", fill: "#ef4444", ink: "#ffffff" },
  yellow: { label: "Yellow", fill: "#facc15", ink: "#111111" },
  green: { label: "Green", fill: "#22c55e", ink: "#111111" },
  blue: { label: "Blue", fill: "#3b82f6", ink: "#ffffff" }
} as const
/** Stroke widths, arrowheads, markers and label text all scale together. */
export const MARK_SIZES = {
  small: { label: "Small", scale: 0.6 },
  medium: { label: "Medium", scale: 1 },
  large: { label: "Large", scale: 1.8 },
  huge: { label: "Extra large", scale: 3 }
} as const
export const MAX_MARKS = 100
export const MAX_PEN_POINTS = 2000
/** Image pixels a pen stroke moves before it records another point. */
export const MIN_PEN_STEP = 2
export const MAX_LABEL_CHARS = 200
/** The shortest drag, in image pixels, that draws an arrow or a rectangle. */
const MIN_DRAG = 4
/** The steps a Shift-drawn arrow turns in. */
const SNAP_ANGLE = Math.PI / 12
/** Marks are sized in units of the image's long side, so they look the same on any image. */
const UNIT_FRACTION = 1 / 400
const MIN_UNIT_PX = 3
const HEAD_UNITS = 5
const MARKER_UNITS = 4
const FONT_UNITS = 5
export const LABEL_PADDING_FONTS = 0.3
const CORNERS = ["nw", "ne", "se", "sw"] as const
export const MAX_NAME_CHARS = 120
const MAX_ELEMENT_CHARS = 200
const MAX_ELEMENT_TEXT_CHARS = 80

export type MarkColor = keyof typeof MARK_COLORS
export type MarkSizeName = keyof typeof MARK_SIZES
export type MarkStyle = { color: MarkColor; size: MarkSizeName }
export type Point = { x: number; y: number }
export type Box = { x: number; y: number; width: number; height: number }
export type Mark = MarkStyle & (
  | { kind: "arrow"; from: Point; to: Point }
  | ({ kind: "rect"; fill?: boolean } & Box)
  | { kind: "pen"; points: Point[] }
  | { kind: "text"; at: Point; text: string }
  | { kind: "marker"; at: Point; n: number }
)
export type Tool = Mark["kind"]
export type DragTool = Extract<Tool, "arrow" | "rect" | "pen">
/** An element of a screenshot, positioned in its image pixels. */
export type ShotElement = { tag: string; selector: string; text: string; box: Box }
export type ImageInfo = { name: string; width: number; height: number }
export type Size = { width: number; height: number }
type Corner = (typeof CORNERS)[number]
/** What a drag in the select tool takes hold of: the whole mark, an arrow's end, or a box corner. */
export type Handle = "move" | "from" | "to" | Corner
export type Grab = { index: number; handle: Handle }
/** The width of `text` drawn as a label at `font` pixels. */
export type Measure = (text: string, font: number) => number

export function markSize(image: Size, size: MarkSizeName) {
  const unit = Math.max(MIN_UNIT_PX, Math.max(image.width, image.height) * UNIT_FRACTION) * MARK_SIZES[size].scale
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

/** A new mark at `at`. Only a box takes `fill`. */
export function beginMark(tool: DragTool, style: MarkStyle, at: Point, fill = false): Mark {
  switch (tool) {
    case "arrow":
      return { kind: "arrow", ...style, from: at, to: at }
    case "rect":
      return withFill({ kind: "rect", ...style, ...at, width: 0, height: 0 }, fill)
    case "pen":
      return { kind: "pen", ...style, points: [at] }
  }
}

/** `mark` with its highlight fill on or off. Only a box has one. */
export function withFill(mark: Mark, fill: boolean): Mark {
  if (mark.kind !== "rect") return mark
  const { fill: _, ...empty } = mark
  return fill ? { ...empty, fill } : empty
}

/** Where a drag from `from` to `to` ends with Shift held: a box turns square on its longer side, and
 * an arrow turns to the nearest 15°. Either shrinks toward `from` to stay inside `image`. */
export function constrain(kind: Tool, from: Point, to: Point, image: Size): Point {
  const [dx, dy] = [to.x - from.x, to.y - from.y]
  if (kind === "rect") {
    const [sx, sy] = [Math.sign(dx) || 1, Math.sign(dy) || 1]
    const side = Math.min(
      Math.max(Math.abs(dx), Math.abs(dy)),
      sx < 0 ? from.x : image.width - from.x,
      sy < 0 ? from.y : image.height - from.y
    )
    return { x: from.x + sx * side, y: from.y + sy * side }
  }
  if (kind === "arrow") {
    const angle = Math.round(Math.atan2(dy, dx) / SNAP_ANGLE) * SNAP_ANGLE
    const [cos, sin] = [Math.cos(angle), Math.sin(angle)]
    const room = (step: number, at: number, limit: number) =>
      step > 0 ? (limit - at) / step : step < 0 ? -at / step : Infinity
    const length = Math.min(Math.hypot(dx, dy), room(cos, from.x, image.width), room(sin, from.y, image.height))
    return { x: from.x + cos * length, y: from.y + sin * length }
  }
  return to
}

/** `mark` as a drag that started at `from` now reaches `to`. */
export function extendMark(mark: Mark, from: Point, to: Point): Mark {
  switch (mark.kind) {
    case "arrow":
      return { ...mark, to }
    case "rect":
      return { ...mark, ...spanned(from, to) }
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
    case "pen":
      return boxAround(mark.points)
    case "text":
    case "marker":
      return { ...mark.at, width: 0, height: 0 }
  }
}

function boxAround(points: Point[]): Box {
  const xs = points.map((point) => point.x)
  const ys = points.map((point) => point.y)
  const [x, y] = [Math.min(...xs), Math.min(...ys)]
  return { x, y, width: Math.max(...xs) - x, height: Math.max(...ys) - y }
}

/** The points that place a mark: moving them all moves it. */
function anchors(mark: Mark): Point[] {
  switch (mark.kind) {
    case "arrow":
      return [mark.from, mark.to]
    case "rect":
      return [corner(mark, "nw"), corner(mark, "se")]
    case "pen":
      return mark.points
    case "text":
    case "marker":
      return [mark.at]
  }
}

function corner(box: Box, which: Corner): Point {
  return {
    x: which.endsWith("e") ? box.x + box.width : box.x,
    y: which.startsWith("s") ? box.y + box.height : box.y
  }
}

export function labelBox(at: Point, text: string, font: number, measure: Measure): Box {
  const padding = font * LABEL_PADDING_FONTS
  return { ...at, width: measure(text, font) + padding * 2, height: font + padding * 2 }
}

/** The area a mark is drawn over, which the editor outlines when it is selected. */
export function outline(mark: Mark, image: Size, measure: Measure): Box {
  const { marker, font } = markSize(image, mark.size)
  switch (mark.kind) {
    case "text":
      return labelBox(mark.at, mark.text, font, measure)
    case "marker":
      return { x: mark.at.x - marker, y: mark.at.y - marker, width: marker * 2, height: marker * 2 }
    default:
      return boxAround(anchors(mark))
  }
}

/** The area all of `list` is drawn over. */
export function outlineAll(list: Mark[], image: Size, measure: Measure): Box {
  return boxAround(
    list.flatMap((mark) => {
      const { x, y, width, height } = outline(mark, image, measure)
      return [{ x, y }, { x: x + width, y: y + height }]
    })
  )
}

/** The points of a mark the select tool can drag on their own to reshape it. */
export function handles(mark: Mark): { handle: Handle; at: Point }[] {
  switch (mark.kind) {
    case "arrow":
      return [
        { handle: "from", at: mark.from },
        { handle: "to", at: mark.to }
      ]
    case "rect":
      return CORNERS.map((handle) => ({ handle, at: corner(mark, handle) }))
    default:
      return []
  }
}

const distance = (a: Point, b: Point) => Math.hypot(a.x - b.x, a.y - b.y)

function segmentDistance(point: Point, a: Point, b: Point) {
  const [dx, dy] = [b.x - a.x, b.y - a.y]
  const length = dx * dx + dy * dy
  const along = length ? Math.min(1, Math.max(0, ((point.x - a.x) * dx + (point.y - a.y) * dy) / length)) : 0
  return distance(point, { x: a.x + along * dx, y: a.y + along * dy })
}

function pathDistance(point: Point, path: Point[]) {
  return Math.min(...path.map((to, index) => segmentDistance(point, path[Math.max(0, index - 1)], to)))
}

const grown = (box: Box, by: number): Box => ({
  x: box.x - by,
  y: box.y - by,
  width: box.width + by * 2,
  height: box.height + by * 2
})

function hits(mark: Mark, point: Point, reach: number, image: Size, measure: Measure) {
  const { stroke, head, marker, font } = markSize(image, mark.size)
  const line = reach + stroke
  switch (mark.kind) {
    case "arrow":
      return segmentDistance(point, mark.from, mark.to) <= line || distance(point, mark.to) <= head + reach
    case "rect":
      return mark.fill
        ? contains(grown(mark, line), point)
        : pathDistance(point, [...CORNERS, "nw" as const].map((which) => corner(mark, which))) <= line
    case "pen":
      return pathDistance(point, mark.points) <= line
    case "text":
      return contains(grown(labelBox(mark.at, mark.text, font, measure), reach), point)
    case "marker":
      return distance(point, mark.at) <= marker + reach
  }
}

/** What a press at `point` takes hold of: a handle of the selected mark first, else the topmost
 * mark within `reach` image pixels. An empty box is held by its edge, so marks inside it stay
 * reachable, and a filled one anywhere on it. */
export function grabAt(
  list: Mark[],
  selected: number | null,
  point: Point,
  reach: number,
  image: Size,
  measure: Measure
): Grab | null {
  const held = selected === null ? undefined : list[selected]
  const handle = held && handles(held).find(({ at }) => distance(point, at) <= reach)
  if (handle && selected !== null) return { index: selected, handle: handle.handle }
  const index = list.findLastIndex((mark) => hits(mark, point, reach, image, measure))
  return index < 0 ? null : { index, handle: "move" }
}

/** The marks within `reach` of the path from `from` to `to`, which an eraser drag touches. The path
 * is sampled every `reach` image pixels, so a fast drag still catches a thin stroke. */
export function marksAlong(list: Mark[], from: Point, to: Point, reach: number, image: Size, measure: Measure): number[] {
  const steps = Math.max(1, Math.ceil(distance(from, to) / reach))
  const samples = Array.from({ length: steps + 1 }, (_, step) => ({
    x: from.x + ((to.x - from.x) * step) / steps,
    y: from.y + ((to.y - from.y) * step) / steps
  }))
  return list.flatMap((mark, index) => (samples.some((point) => hits(mark, point, reach, image, measure)) ? [index] : []))
}

const within = (value: number, low: number, high: number) => Math.min(high, Math.max(low, value))

/** How far `marks` can move by `dx` and `dy` together before one of them leaves the image. */
function shiftWithin(marks: Mark[], dx: number, dy: number, image: Size): Point {
  const box = boxAround(marks.flatMap(anchors))
  return {
    x: within(dx, -box.x, image.width - box.x - box.width),
    y: within(dy, -box.y, image.height - box.y - box.height)
  }
}

function shiftMark(mark: Mark, { x, y }: Point): Mark {
  const shift = (point: Point) => ({ x: point.x + x, y: point.y + y })
  switch (mark.kind) {
    case "arrow":
      return { ...mark, from: shift(mark.from), to: shift(mark.to) }
    case "rect":
      return { ...mark, ...shift(mark) }
    case "pen":
      return { ...mark, points: mark.points.map(shift) }
    case "text":
    case "marker":
      return { ...mark, at: shift(mark.at) }
  }
}

/** `list` with the marks at `indices` moved together by `dx` and `dy`, stopping as a group at the
 * image's edge. */
export function moveMarks(list: Mark[], indices: number[], dx: number, dy: number, image: Size): Mark[] {
  const moving = indices.map((index) => list[index])
  if (!moving.length) return list
  const shift = shiftWithin(moving, dx, dy, image)
  return list.map((mark, index) => (indices.includes(index) ? shiftMark(mark, shift) : mark))
}

/** Where a move from `from` to `to` ends with Shift held: along the axis it went further on. */
export function straight(from: Point, to: Point): Point {
  return Math.abs(to.x - from.x) >= Math.abs(to.y - from.y) ? { x: to.x, y: from.y } : { x: from.x, y: to.y }
}

/** `mark` with `handle` dragged from `from` to `to`, kept inside `image`. With `constrained`, as
 * Shift holds it, a box corner or an arrow end follows `constrain` around the point that stays. */
export function dragMark(mark: Mark, handle: Handle, from: Point, to: Point, image: Size, constrained = false): Mark {
  const [dx, dy] = [to.x - from.x, to.y - from.y]
  const shifted = (point: Point) => ({ x: within(point.x + dx, 0, image.width), y: within(point.y + dy, 0, image.height) })
  const around = (anchor: Point, point: Point) =>
    constrained ? constrain(mark.kind, anchor, shifted(point), image) : shifted(point)
  if (handle === "move") return shiftMark(mark, shiftWithin([mark], dx, dy, image))
  if (mark.kind === "arrow" && handle === "from") return { ...mark, from: around(mark.to, mark.from) }
  if (mark.kind === "arrow" && handle === "to") return { ...mark, to: around(mark.from, mark.to) }
  if (mark.kind === "rect" && handle !== "from" && handle !== "to") {
    const opposite = corner(mark, CORNERS[(CORNERS.indexOf(handle) + 2) % CORNERS.length])
    return extendMark(mark, opposite, around(opposite, corner(mark, handle)))
  }
  return mark
}

/** `list` without the marks at `indices`. Markers count down past removed ones to close the gaps. */
export function removeMarks(list: Mark[], indices: number[]): Mark[] {
  if (!indices.length) return list
  const removed = indices.flatMap((index) => (list[index]?.kind === "marker" ? [list[index].n] : []))
  return list
    .filter((_, index) => !indices.includes(index))
    .map((mark) => {
      if (mark.kind !== "marker") return mark
      const below = removed.filter((n) => n < mark.n).length
      return below ? { ...mark, n: mark.n - below } : mark
    })
}

/** `list` with copies of the marks at `indices` added on top, `offset` image pixels down and right
 * where the image has room. Copied markers take the next numbers. */
export function duplicateMarks(
  list: Mark[],
  indices: number[],
  offset: number,
  image: Size
): { list: Mark[]; indices: number[] } {
  const copies = indices.map((index) => list[index])
  const shift = shiftWithin(copies, offset, offset, image)
  let n = nextMarker(list)
  const added = copies.map((mark) => {
    const copy = shiftMark(mark, shift)
    return copy.kind === "marker" ? { ...copy, n: n++ } : copy
  })
  return { list: [...list, ...added], indices: added.map((_, index) => list.length + index) }
}

/** The marks drawn wholly inside `box`, which a selection box picks. */
export function marksInBox(list: Mark[], box: Box, image: Size, measure: Measure): number[] {
  const inside = (area: Box) =>
    area.x >= box.x && area.y >= box.y && area.x + area.width <= box.x + box.width && area.y + area.height <= box.y + box.height
  return list.flatMap((mark, index) => (inside(outline(mark, image, measure)) ? [index] : []))
}

/** The box a drag from `from` to `to` spans, whichever way it went. */
export function spanned(from: Point, to: Point): Box {
  return { x: Math.min(from.x, to.x), y: Math.min(from.y, to.y), width: Math.abs(to.x - from.x), height: Math.abs(to.y - from.y) }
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
      return [`${mark.fill ? "highlighted " : ""}rectangle ${size(mark)} at ${at(mark)}`, "around"]
    case "pen":
      return [`pen stroke within ${size(bounds(mark))} at ${at(bounds(mark))}`, "around"]
    case "text":
      return [`label ${JSON.stringify(oneLine(mark.text, MAX_LABEL_CHARS))} at ${at(mark.at)}`, "on"]
    case "marker":
      return [`marker ${mark.n} at ${at(mark.at)}`, "on"]
  }
}

/** Where `box` lies: its top left, with its size when it has one. */
export function placed(box: Box): string {
  return box.width || box.height ? `${size(box)} at ${at(box)}` : at(box)
}

/** One mark as the model reads it, in the image's pixels. */
export function markPhrase(mark: Mark): string {
  return `${mark.color} ${markText(mark)[0]}`
}

/** What the model reads about the marks on an image, in the image's pixels. Element text comes
 * from the page, and label text from the user, so both are flattened and clipped. */
export function describeMarks(list: Mark[], image: ImageInfo, elements: ShotElement[] = []): string {
  const lines = list.map((mark) => {
    const [, relation] = markText(mark)
    const element = elementUnder(bounds(mark), elements)
    return `- ${markPhrase(mark)}${element ? `, ${relation} ${elementText(element)}` : ""}`
  })
  return [
    `Marks the user drew on image "${oneLine(image.name, MAX_NAME_CHARS)}" (${size(image)} px), positions in its pixels from the top left:`,
    ...lines
  ].join("\n")
}
