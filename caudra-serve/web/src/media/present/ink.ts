import { DRAWING_LIMITS } from "@/drawing/limits"
import { boxOf, isFields, type Box, type Fields } from "@/drawing/restore"
import { randomId } from "@/lib/random-id"
import { changedFrame } from "./change"

export const INK_TOOLS = ["pen", "highlighter"] as const
export const INK_COLORS = ["red", "blue", "green", "yellow", "ink"] as const
/** The most points one stroke keeps, well within what a freehand stroke in a drawing holds. */
export const MAX_STROKE_POINTS = 2_000
/** The most strokes one slide holds. */
export const MAX_PAGE_STROKES = 300
/** The most coordinates the strokes of every slide of a talk hold together. */
export const MAX_TALK_POINTS = 500_000
/** How many changes to a page's ink undo reaches back. */
const MAX_UNDO = 100
/** The least gap between the points a stroke keeps, in slide widths: nearer moves are dropped. */
const POINT_GAP = 0.002
/** How far around the pointer the eraser reaches, in slide widths. */
export const ERASER_RADIUS = 0.01
/** A stroke's width and opacity, in slide widths and from 0 to 1. */
export const INK_WIDTH: Readonly<Record<InkTool, number>> = { pen: 0.004, highlighter: 0.024 }
export const INK_OPACITY: Readonly<Record<InkTool, number>> = { pen: 1, highlighter: 0.4 }
/** The colours of the Excalidraw palette the strokes take. `ink` is the palette's black, which the
 * dark theme draws light, as it draws the slides. */
const PALETTE: Readonly<Record<InkColor, string>> = { red: "#e03131", blue: "#1971c2", green: "#2f9e44", yellow: "#fab005", ink: "#1e1e1e" }
const DARK_INK = "#f8f9fa"
/** The pinned renderer draws a freehand stroke of constant width this many stroke widths across, as
 * `CONSTANT_SIZE` in `@/drawing/freedraw` says. */
const CONSTANT_OUTLINE = 1.4
const KEPT_STREAMLINE = 0.5
/** A kept stroke's opacity, from 0 to 100 as Excalidraw keeps it. */
const KEPT_OPACITY: Readonly<Record<InkTool, number>> = { pen: 100, highlighter: 40 }
/** Kept points are rounded to this many scene units. */
const KEPT_PRECISION = 100
/** Paths on screen are rounded to this share of a slide width. */
const PATH_PRECISION = 1e5
const SEED_BOUND = 2 ** 31
const STROKE_ID_LENGTH = 64

export type InkTool = (typeof INK_TOOLS)[number]
export type InkColor = (typeof INK_COLORS)[number]
/** What a drag in ink mode does: draws with a tool, or erases whole strokes. */
export type InkMode = InkTool | "eraser"

/** A stroke over a slide: its points as `x, y` pairs in one array, each a share of the slide's
 * width or height from its top left corner, so the stroke keeps its place at any size. */
export interface Stroke {
  id: string
  tool: InkTool
  color: InkColor
  points: number[]
}

/** The ink over one slide, and the strokes it held before each change undo reaches and after each it
 * undid. */
export interface InkPage {
  strokes: readonly Stroke[]
  past: readonly (readonly Stroke[])[]
  future: readonly (readonly Stroke[])[]
}

export const EMPTY_PAGE: InkPage = { strokes: [], past: [], future: [] }

/** How many coordinates the strokes of `pages` hold. */
export function inkPoints(pages: Iterable<InkPage>): number {
  let count = 0
  for (const { strokes } of pages) for (const { points } of strokes) count += points.length
  return count
}

/** Whether the talk whose ink `pages` holds stays within the ink a talk holds once the slide of the
 * frame `at` holds `page`. */
export function talkInkFits(pages: ReadonlyMap<string, InkPage>, at: string, page: InkPage): boolean {
  const others = [...pages].filter(([frame]) => frame !== at).map(([, held]) => held)
  return inkPoints([...others, page]) <= MAX_TALK_POINTS
}

/** The colour `color` draws in on a slide of `theme`. */
export function inkColor(color: InkColor, theme: "light" | "dark"): string {
  return color === "ink" && theme === "dark" ? DARK_INK : PALETTE[color]
}

/** Whether a stroke holding `points` keeps the point `x`, `y` on a slide `aspect` times as wide as
 * tall: its first, or one far enough from the last while the stroke has room. */
export function takesPoint(points: readonly number[], x: number, y: number, aspect: number): boolean {
  if (points.length === 0) return true
  if (points.length >= MAX_STROKE_POINTS * 2) return false
  return Math.hypot(x - points.at(-2)!, (y - points.at(-1)!) / aspect) >= POINT_GAP
}

/** The SVG path of `points` in a view box one slide width across: through the middle of each pair
 * of neighbouring points, curved toward the point between them. A single point is a dot. */
export function strokePath(points: readonly number[], aspect: number): string {
  const at = (index: number) => `${round(points[index * 2]!)} ${round(points[index * 2 + 1]! / aspect)}`
  const count = points.length / 2
  if (count === 0) return ""
  if (count < 3) return `M${at(0)}L${at(count - 1)}`
  let path = `M${at(0)}`
  for (let index = 1; index < count - 1; index++) {
    const [x, y, nextX, nextY] = points.slice(index * 2, index * 2 + 4) as [number, number, number, number]
    path += `Q${at(index)} ${round((x + nextX) / 2)} ${round((y + nextY) / 2 / aspect)}`
  }
  return `${path}L${at(count - 1)}`
}

/** Whether the eraser at `x`, `y` on a slide `aspect` times as wide as tall touches `stroke`. */
export function touches(stroke: Stroke, x: number, y: number, aspect: number): boolean {
  const reach = ERASER_RADIUS + INK_WIDTH[stroke.tool] / 2
  const { points } = stroke
  const [px, py] = [x, y / aspect]
  for (let index = 0; index < points.length; index += 2) {
    const [ax, ay] = [points[index]!, points[index + 1]! / aspect]
    const [bx, by] = index + 3 < points.length ? [points[index + 2]!, points[index + 3]! / aspect] : [ax, ay]
    if (segmentDistance(px, py, ax, ay, bx, by) <= reach) return true
  }
  return false
}

/** The places the eraser passes on its way from `from` to `x`, `y` on a slide `aspect` times as wide
 * as tall, near enough to each other that it misses no stroke between them. */
export function eraserSteps(from: readonly [number, number] | null, x: number, y: number, aspect: number): [number, number][] {
  if (from === null) return [[x, y]]
  const steps = Math.max(1, Math.ceil(Math.hypot(x - from[0], (y - from[1]) / aspect) / ERASER_RADIUS))
  return Array.from({ length: steps }, (_, index) => [from[0] + ((x - from[0]) * (index + 1)) / steps, from[1] + ((y - from[1]) * (index + 1)) / steps])
}

/** `page` holding `strokes`, a change undo takes back. */
export function changed(page: InkPage, strokes: readonly Stroke[]): InkPage {
  return { strokes, past: [...page.past, page.strokes].slice(-MAX_UNDO), future: [] }
}

/** `page` with `stroke` drawn, or as it was when it holds as many strokes as a page holds. */
export function withStroke(page: InkPage, stroke: Stroke): InkPage {
  return page.strokes.length >= MAX_PAGE_STROKES ? page : changed(page, [...page.strokes, stroke])
}

/** `page` without the strokes `ids` names, or as it was when it holds none of them. */
export function erased(page: InkPage, ids: ReadonlySet<string>): InkPage {
  const strokes = page.strokes.filter(({ id }) => !ids.has(id))
  return strokes.length === page.strokes.length ? page : changed(page, strokes)
}

export function cleared(page: InkPage): InkPage {
  return page.strokes.length === 0 ? page : changed(page, [])
}

export function undone(page: InkPage): InkPage {
  const before = page.past.at(-1)
  return before === undefined ? page : { strokes: before, past: page.past.slice(0, -1), future: [...page.future, page.strokes] }
}

export function redone(page: InkPage): InkPage {
  const after = page.future.at(-1)
  return after === undefined ? page : { strokes: after, past: [...page.past, page.strokes], future: page.future.slice(0, -1) }
}

/** `page` once the strokes `ids` names are in the drawing: without them, and with nothing to undo,
 * so undo never brings back a stroke the slide's picture already shows. */
export function forgotten(page: InkPage, ids: ReadonlySet<string>): InkPage {
  return { strokes: page.strokes.filter(({ id }) => !ids.has(id)), past: [], future: [] }
}

/** Whether `value` is a stroke, as a window that shows ink takes one from another. */
export function isStroke(value: unknown): value is Stroke {
  if (!isFields(value)) return false
  const { id, tool, color, points } = value
  return (
    typeof id === "string" &&
    id.length <= STROKE_ID_LENGTH &&
    INK_TOOLS.some((known) => known === tool) &&
    INK_COLORS.some((known) => known === color) &&
    Array.isArray(points) &&
    points.length >= 2 &&
    points.length <= MAX_STROKE_POINTS * 2 &&
    points.length % 2 === 0 &&
    points.every((point) => typeof point === "number" && point >= 0 && point <= 1)
  )
}

/** `stroke` as an Excalidraw freehand element in the frame `frame` whose area is `box`, shown from
 * step `step` of its slide, at the width, colour and opacity it shows at, as an editor would add it.
 * A dot holds its point twice, as restore deletes a freehand stroke of one point. */
export function freedrawOf(stroke: Stroke, box: Pick<Box, "left" | "top" | "width" | "height">, frame: string, step: number, now = Date.now(), random = Math.random): Fields {
  const scene: [number, number][] = []
  for (let index = 0; index < stroke.points.length; index += 2) scene.push([box.left + stroke.points[index]! * box.width, box.top + stroke.points[index + 1]! * box.height])
  const [[x, y]] = scene as [[number, number]]
  if (scene.length === 1) scene.push([x, y])
  const points = scene.map(([px, py]) => [kept(px - x), kept(py - y)])
  const xs = points.map(([px]) => px!)
  const ys = points.map(([, py]) => py!)
  return {
    id: randomId(),
    type: "freedraw",
    x: kept(x),
    y: kept(y),
    width: Math.max(...xs) - Math.min(...xs),
    height: Math.max(...ys) - Math.min(...ys),
    angle: 0,
    strokeColor: PALETTE[stroke.color],
    backgroundColor: "transparent",
    fillStyle: "solid",
    strokeWidth: Math.min(DRAWING_LIMITS.strokeWidth, kept((INK_WIDTH[stroke.tool] * box.width) / CONSTANT_OUTLINE)),
    strokeStyle: "solid",
    roughness: 0,
    opacity: KEPT_OPACITY[stroke.tool],
    groupIds: [],
    frameId: frame,
    index: null,
    roundness: null,
    seed: Math.floor(random() * SEED_BOUND),
    version: 1,
    versionNonce: Math.floor(random() * SEED_BOUND),
    isDeleted: false,
    boundElements: null,
    updated: now,
    link: null,
    locked: false,
    points,
    pressures: [],
    simulatePressure: true,
    strokeOptions: { variability: "constant", streamline: KEPT_STREAMLINE },
    ...(step > 0 && { customData: { slide: { step } } }),
  }
}

/** The drawing file `text` with `strokes`, drawn over the slide of the frame `frame`, added on top as
 * freehand elements in that frame where the file has it now, each shown from the step `stepOf` says
 * it was drawn at, as `changedFrame` writes it. */
export function fileWithInk(text: string, frame: string, strokes: readonly Stroke[], stepOf: (stroke: Stroke) => number, now = Date.now()): string {
  return changedFrame(text, frame, (elements, index) => {
    const box = boxOf(elements[index]!)
    return [...elements, ...strokes.map((stroke) => freedrawOf(stroke, box, frame, stepOf(stroke), now))]
  })
}

function round(value: number): number {
  return Math.round(value * PATH_PRECISION) / PATH_PRECISION
}

function kept(value: number): number {
  return Math.round(value * KEPT_PRECISION) / KEPT_PRECISION
}

function segmentDistance(px: number, py: number, ax: number, ay: number, bx: number, by: number): number {
  const [dx, dy] = [bx - ax, by - ay]
  const length = dx * dx + dy * dy
  const share = length === 0 ? 0 : Math.max(0, Math.min(1, ((px - ax) * dx + (py - ay) * dy) / length))
  return Math.hypot(px - (ax + share * dx), py - (ay + share * dy))
}
