/** What the pinned Excalidraw's restore makes of an element before a picture draws it: the defaults
 * it fills in, the legacy fields it reads, the elements it deletes as too small to see, and which
 * elements draw which texts as their labels. Each function takes elements whose fields
 * `openDrawing` has checked. */

export type Fields = Readonly<Record<string, unknown>>
export type Point = readonly number[]

/** An element's area once restore normalizes it, and its points, relative to `left` and `top`'s origin. */
export interface Box {
  left: number
  top: number
  width: number
  height: number
  points: readonly Point[]
}

const DEFAULT_STROKE_WIDTH = 2
const DEFAULT_ROUGHNESS = 1
const DEFAULT_STROKE_COLOR = "#1e1e1e"
const DEFAULT_FONT_SIZE = 20
/** A sticky note is at least this wide and tall, and this tall when nothing sets its height. */
const STICKY_NOTE_MIN_SIZE = 75
const STICKY_NOTE_SIZE = 250
/** Restore deletes an arrow of two points closer than this to each other either way. */
const INVISIBLE_ARROW = 0.1
/** A segment of an elbow arrow within this of level or upright counts as at right angles. */
const ELBOW_TOLERANCE = 1
const CARRIAGE_RETURN = 13
const LINE_FEED = 10
const TEXT = "text"
const ARROW = "arrow"
const LINE_TYPE = "line"
const LEGACY_LINE = "draw"
const STICKY_NOTE = "stickynote"
const LABEL_ENTRY = "text"
/** The types restore reads the points of before it knows whether they are too small to see. */
const POINTED: ReadonlySet<string> = new Set([LINE_TYPE, ARROW, "freedraw"])
const PATHS: ReadonlySet<string> = new Set([LINE_TYPE, LEGACY_LINE, ARROW, "freedraw"])
/** The types that draw a placeholder instead of their labels. */
const PAGES: ReadonlySet<string> = new Set(["iframe", "embeddable"])
const FRAMES: ReadonlySet<string> = new Set(["frame", "magicframe"])

export function kindOf(element: Fields): string {
  return typeof element.type === "string" ? element.type : ""
}

export function numberOf(value: unknown): number {
  return typeof value === "number" ? value : 0
}

export function isFields(value: unknown): value is Fields {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

export function strokeWidthOf(element: Fields): number {
  return numberOf(element.strokeWidth) || DEFAULT_STROKE_WIDTH
}

/** The roughness restore gives an element: its own, or the default when it has none. */
export function roughnessOf(element: Fields): number {
  return typeof element.roughness === "number" ? element.roughness : DEFAULT_ROUGHNESS
}

/** The colour restore gives an element's strokes: its own, or the default when it has none. */
export function strokeColorOf(element: Fields): unknown {
  return element.strokeColor || DEFAULT_STROKE_COLOR
}

/** The id a text names as its container, as restore reads it: a `containerId` that is not empty, or null. */
export function containerIdOf(text: Fields): string | null {
  return typeof text.containerId === "string" && text.containerId !== "" ? text.containerId : null
}

/** The ids of the elements `element` lists as bound to it, as restore reads its list: those of a
 * truthy `boundElementIds`, else those of its `boundElements` entries. */
export function boundIds(element: Fields): readonly unknown[] {
  if (element.boundElementIds) return element.boundElementIds as unknown[]
  return Array.isArray(element.boundElements) ? (element.boundElements as Fields[]).map((entry) => entry.id) : []
}

/** Whether each segment of a path is level or upright, as the pinned version checks an elbow arrow's. */
export function rightAngled(points: readonly Point[]): boolean {
  return points.every((point, index) => index === 0 || Math.abs(point[0] - points[index - 1][0]) < ELBOW_TOLERANCE || Math.abs(point[1] - points[index - 1][1]) < ELBOW_TOLERANCE)
}

/** The text a text element draws: restore makes anything else empty. */
export function textOf(element: Fields): string {
  return typeof element.text === "string" ? element.text : ""
}

/** The font size of a text: the one its legacy `font` names, else its own, else the default. */
export function fontSizeOf(element: Fields): number {
  const size = typeof element.font === "string" ? legacyFontSize(element.font) : element.fontSize
  return typeof size === "number" && Number.isFinite(size) ? size : DEFAULT_FONT_SIZE
}

/** The size the first word of a legacy `font` such as `20px Virgil` names, or NaN unless it is a
 * decimal number of pixels. */
export function legacyFontSize(font: string): number {
  const [size] = font.split(" ")
  return /^\d+(\.\d+)?px$/.test(size) ? Number(size.slice(0, -2)) : Number.NaN
}

/** A text's line height: its own when it sets one, else what its height gives each line, else null
 * for its font's own, which the pinned fonts keep between 1.15 and 1.25. */
export function lineHeightOf(element: Fields): number | null {
  if (element.lineHeight) return numberOf(element.lineHeight)
  if (!element.height) return null
  const detected = numberOf(element.height) / lineCount(textOf(element)) / fontSizeOf(element)
  return Number.isFinite(detected) && detected > 0 ? detected : null
}

/** The lines `text` draws in: restore and the renderer break it at each CR LF, CR, and LF. */
export function lineCount(text: string): number {
  let lines = 1
  for (let index = 0; index < text.length; index++) {
    const code = text.charCodeAt(index)
    if (code === CARRIAGE_RETURN) {
      lines++
      if (text.charCodeAt(index + 1) === LINE_FEED) index++
    } else if (code === LINE_FEED) lines++
  }
  return lines
}

/** Whether restore deletes `element` as too small to see, read from its fields as the file holds
 * them: a path of fewer than two points, an arrow whose two points meet, or anything else that is
 * exactly zero across and down. */
export function invisiblySmall(element: Fields): boolean {
  const type = kindOf(element)
  if (!POINTED.has(type)) return element.width === 0 && element.height === 0
  const points = pointsOf(element)
  if (points.length < 2) return true
  if (type !== ARROW || points.length !== 2) return false
  const [[x1, y1], [x2, y2]] = points
  return Math.abs(x1 - x2) < INVISIBLE_ARROW && Math.abs(y1 - y2) < INVISIBLE_ARROW
}

/** Whether a picture draws `element`: restore keeps it, as it deletes elements too small to see and
 * texts with no text. */
export function drawn(element: Fields): boolean {
  return !element.isDeleted && !invisiblySmall(element) && !(kindOf(element) === TEXT && textOf(element) === "")
}

/** The points of a path that are pairs of finite numbers, skipping the rest as the `drawing` module
 * does, so a malformed point never stops a slide from drawing. */
export function pointsOf(element: Fields): readonly Point[] {
  if (!Array.isArray(element.points)) return []
  const held: unknown[] = element.points
  return (held.every(isPoint) ? held : held.filter(isPoint)) as Point[]
}

function isPoint(value: unknown): boolean {
  return Array.isArray(value) && value.length === 2 && value.every((coordinate) => typeof coordinate === "number" && Number.isFinite(coordinate))
}

/** The area restore gives `element`: sizes made positive, a sticky note grown to its least size,
 * and a path measured from its points, made up from its size when it holds fewer than two. */
export function boxOf(element: Fields): Box {
  const type = kindOf(element)
  const x = numberOf(element.x)
  const y = numberOf(element.y)
  if (PATHS.has(type)) {
    const held = pointsOf(element)
    const points = held.length < 2 && type !== "freedraw" ? [[0, 0], [numberOf(element.width), numberOf(element.height)]] : held
    if (points.length === 0) return { left: x, top: y, width: 0, height: 0, points }
    let [left, top, right, bottom] = [Infinity, Infinity, -Infinity, -Infinity]
    for (const [px, py] of points) {
      left = Math.min(left, px)
      top = Math.min(top, py)
      right = Math.max(right, px)
      bottom = Math.max(bottom, py)
    }
    return { left: x + left, top: y + top, width: right - left, height: bottom - top, points }
  }
  const width = numberOf(element.width)
  const height = numberOf(element.height)
  const box = { left: Math.min(x, x + width), top: Math.min(y, y + height), width: Math.abs(width), height: Math.abs(height), points: [] }
  if (type !== STICKY_NOTE) return box
  const declared = numberOf(element.baseHeight ?? element.maxHeight ?? element.height)
  const baseHeight = Math.max(declared || box.height || STICKY_NOTE_SIZE, STICKY_NOTE_MIN_SIZE)
  return { ...box, width: Math.max(box.width, STICKY_NOTE_MIN_SIZE), height: Math.max(box.height, baseHeight) }
}

/** How a picture draws the elements it draws: each element's count of times, in the order of
 * `elements`, each draw in turn, and which ids name which drawn element. The renderer skips a text
 * whose container it draws, then draws each element and the element its first `text` entry in
 * `boundElements` names, but for web embeds, which it draws last, as a placeholder instead.
 * Restore renames every later element that reuses an id, so an id names its first element. */
export function drawCounts(elements: readonly Fields[]): { counts: Map<Fields, number>; order: Fields[]; byId: ReadonlyMap<string, Fields> } {
  const live = elements.filter((element) => !element.isDeleted)
  const seen = new Set<unknown>()
  const byId = new Map<string, Fields>()
  for (const element of live) {
    if (!element.id || seen.has(element.id)) continue
    seen.add(element.id)
    if (typeof element.id === "string" && drawn(element)) byId.set(element.id, element)
  }
  const counts = new Map<Fields, number>()
  for (const element of live) if (drawn(element)) counts.set(element, 0)
  const order: Fields[] = []
  for (const element of counts.keys()) {
    if (skipped(element, byId)) continue
    order.push(element)
    const label = PAGES.has(kindOf(element)) ? undefined : byId.get(firstLabelId(element) ?? "")
    if (label) order.push(label)
  }
  for (const element of order) counts.set(element, (counts.get(element) ?? 0) + 1)
  return { counts, order, byId }
}

/** Whether the renderer skips `element` as a label of an element it draws. */
function skipped(element: Fields, byId: ReadonlyMap<string, Fields>): boolean {
  const container = containerIdOf(element)
  return kindOf(element) === TEXT && container !== null && byId.has(container)
}

/** The id of the first `text` entry in an element's bound elements, or null. */
export function firstLabelId(element: Fields): string | null {
  if (element.boundElementIds || !Array.isArray(element.boundElements)) return null
  const entry = (element.boundElements as Fields[]).find((bound) => bound.type === LABEL_ENTRY)
  return typeof entry?.id === "string" && entry.id !== "" ? entry.id : null
}

/** The label the editor draws for `element` once its restore repairs the element's `boundElements`,
 * or undefined: the repair keeps the first entry for each id that names an element, deleted or not,
 * then drops those that name an element it deletes. `holders` gives the elements that hold each id,
 * in file order, and the first keeps the id. */
export function editorLabel(element: Fields, holders: ReadonlyMap<string, readonly Fields[]>): Fields | undefined {
  if (element.boundElementIds || !Array.isArray(element.boundElements)) return undefined
  const seen = new Set<unknown>()
  for (const entry of element.boundElements as Fields[]) {
    const holder = entry.id === "" ? undefined : holders.get(entry.id as string)?.[0]
    if (!holder || seen.has(entry.id)) continue
    seen.add(entry.id)
    if (drawn(holder) && entry.type === LABEL_ENTRY) return holder
  }
  return undefined
}

/** The ids of the texts `element` lists as its labels. */
export function labelIds(element: Fields): string[] {
  if (element.boundElementIds || !Array.isArray(element.boundElements)) return []
  return (element.boundElements as Fields[]).flatMap((bound) => (bound.type === LABEL_ENTRY && typeof bound.id === "string" ? [bound.id] : []))
}

/** Whether a picture clips `element` to a frame it draws, which leaves it out of the picture's bounds. */
export function framed(element: Fields, byId: ReadonlyMap<string, Fields>): boolean {
  if (FRAMES.has(kindOf(element)) || typeof element.frameId !== "string") return false
  const frame = byId.get(element.frameId)
  return frame !== undefined && FRAMES.has(kindOf(frame))
}
