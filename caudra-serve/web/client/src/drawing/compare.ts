import { isFields, kindOf, numberOf, type Fields } from "./restore"
import { capped, NOT_DRAWING } from "./scene"
import { turnedBox } from "./slides"
import type { Frame } from "./work"

/** The most changed elements a diff lists. It counts the rest. */
export const MAX_LISTED_CHANGES = 2_000
/** Fields that change on every save without changing what an element draws. */
const IGNORED: ReadonlySet<string> = new Set(["seed", "versionNonce", "updated", "version", "isDeleted"])
const ORDER = "index"
const TEXTS = ["originalText", "text", "name"]
const STYLES: Readonly<Record<string, string>> = {
  strokeColor: "stroke colour",
  backgroundColor: "fill colour",
  fillStyle: "fill style",
  strokeWidth: "stroke width",
  strokeStyle: "stroke style",
  roughness: "sloppiness",
  opacity: "opacity",
  roundness: "corners",
  fontFamily: "font",
  fontSize: "font size",
  textAlign: "text alignment",
  verticalAlign: "vertical alignment",
  startArrowhead: "start arrowhead",
  endArrowhead: "end arrowhead",
}
const PLACE = ["x", "y"]
const SIZE = ["width", "height"]
const PATH = "points"
const ANGLE = "angle"
const BINDINGS: Readonly<Record<string, string>> = {
  startBinding: "start",
  endBinding: "end",
  boundElements: "bound elements",
  boundElementIds: "bound elements",
  containerId: "container",
}
const FRAME = "frameId"
const IMAGE_FILE = "fileId"
const KNOWN: ReadonlySet<string> = new Set([...IGNORED, ORDER, ...TEXTS, ...Object.keys(STYLES), ...PLACE, ...SIZE, PATH, ANGLE, ...Object.keys(BINDINGS), FRAME, IMAGE_FILE, "id", "type"])
/** The other changed fields a change names before it counts the rest. */
const MAX_NAMED_FIELDS = 5
const DEGREES = 180 / Math.PI
const TURN = 360
const HALF_TURN = 180

/** Why a side of a diff is not compared, from the reason it was refused for. */
export const notCompared = (reason: string) => `Not compared because ${reason}.`

export type ChangeKind = "changed" | "added" | "removed" | "reordered"
/** The kinds in the order a diff lists them. */
export const CHANGE_KINDS: readonly ChangeKind[] = ["changed", "added", "removed", "reordered"]

export type Size = { width: number; height: number }
/** One way an element present on both sides changed. */
export type Detail =
  | { aspect: "text"; old: string; new: string }
  | { aspect: "style"; field: string; old: string; new: string }
  | { aspect: "move"; dx: number; dy: number }
  | { aspect: "resize"; old: Size; new: Size }
  | { aspect: "reshape" }
  | { aspect: "rotation"; degrees: number }
  | { aspect: "binding"; fields: string[] }
  | { aspect: "frame"; old: string | null; new: string | null }
  | { aspect: "image" }
  | { aspect: "order" }
  | { aspect: "other"; fields: string[]; more: number }

/** An element a diff lists: its id and type, the text it or its label shows, how it changed, and
 * the area it covers on each side it is on. Text read from the file is untrusted and capped. */
export interface ElementChange {
  id: string
  kind: ChangeKind
  type: string
  label: string | null
  details: Detail[]
  old: Frame | null
  new: Frame | null
}

/** What changed between two versions of a drawing: the first `MAX_LISTED_CHANGES` changed
 * elements, how many changed of each kind, and the canvas colour when it changed. */
export interface DrawingChanges {
  changes: ElementChange[]
  counts: Record<ChangeKind, number>
  background: { old: string; new: string } | null
}

/** A drawing file's elements and canvas colour, read without the gate a picture needs. */
export interface ParsedDrawing {
  elements: readonly Fields[]
  background: unknown
}

/** The elements and canvas colour of the drawing file `text`. Throws when it is not a drawing. */
export function parsedDrawing(text: string): ParsedDrawing {
  let document: unknown
  try {
    document = JSON.parse(text)
  } catch (error) {
    throw new Error(`${NOT_DRAWING}: ${capped(error instanceof Error ? error.message : String(error))}`)
  }
  if (!isFields(document) || !Array.isArray(document.elements)) throw new Error(NOT_DRAWING)
  return { elements: document.elements.filter(isFields), background: isFields(document.appState) ? document.appState.viewBackgroundColor : undefined }
}

/** What changed from the drawing file `old` to `next`, either null where the file is absent.
 * Throws with the side's name in `labels` and why when a side is not a drawing. */
export function compareTexts(old: string | null, next: string | null, labels: { old: string; new: string }): DrawingChanges {
  const parsed = (text: string | null, label: string) => {
    try {
      return text === null ? null : parsedDrawing(text)
    } catch (error) {
      throw new Error(`${label}: ${notCompared(error instanceof Error ? error.message : String(error))}`)
    }
  }
  return compareDrawings(parsed(old, labels.old), parsed(next, labels.new))
}

/** What changed from `old` to `next`, either absent where the file is, element by element by id.
 * An element deleted on a side counts as absent there. Fields every save rewrites are ignored, and
 * a change of stacking order alone counts as reordered. */
export function compareDrawings(old: ParsedDrawing | null, next: ParsedDrawing | null): DrawingChanges {
  const before = byId(old?.elements ?? [])
  const after = byId(next?.elements ?? [])
  const labels = labelsOf([...before.values(), ...after.values()])
  const found: ElementChange[] = []
  const counts: Record<ChangeKind, number> = { changed: 0, added: 0, removed: 0, reordered: 0 }
  const add = (change: ElementChange) => {
    counts[change.kind]++
    found.push(change)
  }
  for (const [id, element] of after) {
    const was = before.get(id)
    if (!was) add(entry(id, "added", element, labels, [], null, element))
    else {
      const details = detailsOf(was, element)
      if (details.length > 0) add(entry(id, details.length === 1 && details[0].aspect === "order" ? "reordered" : "changed", element, labels, details, was, element))
    }
  }
  for (const [id, element] of before) if (!after.has(id)) add(entry(id, "removed", element, labels, [], element, null))
  const rank = (kind: ChangeKind) => CHANGE_KINDS.indexOf(kind)
  const changes = found.sort((a, b) => rank(a.kind) - rank(b.kind)).slice(0, MAX_LISTED_CHANGES)
  const background = same(old?.background, next?.background) || !old || !next ? null : { old: valueText(old.background), new: valueText(next.background) }
  return { changes, counts, background }
}

/** The smallest area that holds every frame of `frames`, or null when none is given. */
export function unionFrame(frames: readonly (Frame | null)[]): Frame | null {
  const given = frames.filter((frame) => frame !== null)
  if (given.length === 0) return null
  const left = Math.min(...given.map(({ x }) => x))
  const top = Math.min(...given.map(({ y }) => y))
  const right = Math.max(...given.map(({ x, width }) => x + width))
  const bottom = Math.max(...given.map(({ y, height }) => y + height))
  return { x: left, y: top, width: right - left, height: bottom - top }
}

/** How many elements changed of each kind, as "2 changed, 1 added", or null when none did. */
export function countsText(counts: Record<ChangeKind, number>): string | null {
  const said = CHANGE_KINDS.flatMap((kind) => (counts[kind] > 0 ? [`${counts[kind].toLocaleString("en-US")} ${kind}`] : []))
  return said.length > 0 ? said.join(", ") : null
}

/** How `detail` reads in a list of changes. */
export function detailText(detail: Detail): string {
  switch (detail.aspect) {
    case "text":
      return `text ${JSON.stringify(detail.old)} → ${JSON.stringify(detail.new)}`
    case "style":
      return `${detail.field} ${detail.old} → ${detail.new}`
    case "move":
      return `moved ${signed(detail.dx)}, ${signed(detail.dy)}`
    case "resize":
      return `resized ${sizeText(detail.old)} → ${sizeText(detail.new)}`
    case "reshape":
      return "points moved"
    case "rotation":
      return `rotated ${signed(detail.degrees)}°`
    case "binding":
      return `${detail.fields.join(", ")} binding changed`
    case "frame":
      return detail.new === null ? "left its frame" : detail.old === null ? "put in a frame" : "moved to another frame"
    case "image":
      return "image file changed"
    case "order":
      return "stacking order changed"
    case "other":
      return `${detail.fields.join(", ")}${detail.more > 0 ? ` and ${detail.more} more` : ""} changed`
  }
}

/** Each element of `elements` with an id by its id, the first where several share one, as restore
 * keeps it, and deleted ones left out. */
function byId(elements: readonly Fields[]): Map<string, Fields> {
  const found = new Map<string, Fields>()
  const seen = new Set<string>()
  for (const element of elements) {
    if (typeof element.id !== "string" || seen.has(element.id)) continue
    seen.add(element.id)
    if (!element.isDeleted) found.set(element.id, element)
  }
  return found
}

/** The text of each label by the id of the element it labels. */
function labelsOf(elements: readonly Fields[]): Map<string, string> {
  const labels = new Map<string, string>()
  for (const element of elements) if (typeof element.containerId === "string" && textual(element) !== null) labels.set(element.containerId, textual(element)!)
  return labels
}

function entry(id: string, kind: ChangeKind, element: Fields, labels: ReadonlyMap<string, string>, details: Detail[], old: Fields | null, next: Fields | null): ElementChange {
  const label = textual(element) ?? labels.get(id) ?? null
  return { id: capped(id), kind, type: capped(kindOf(element)), label: label === null ? null : capped(label), details, old: old && frameOf(old), new: next && frameOf(next) }
}

function frameOf(element: Fields): Frame {
  const { left, top, width, height } = turnedBox(element)
  return { x: left, y: top, width, height }
}

/** The text `element` shows or names: what was typed, its wrapped text, or a frame's name. */
function textual(element: Fields): string | null {
  for (const field of TEXTS) if (typeof element[field] === "string") return element[field] as string
  return null
}

/** How `next` differs from `old`, the same element on each side. */
function detailsOf(old: Fields, next: Fields): Detail[] {
  const differs = (field: string) => !same(old[field], next[field])
  const details: Detail[] = []
  if (TEXTS.some(differs) && textual(old) !== textual(next)) details.push({ aspect: "text", old: capped(textual(old) ?? ""), new: capped(textual(next) ?? "") })
  for (const [field, name] of Object.entries(STYLES)) if (differs(field)) details.push({ aspect: "style", field: name, old: styleText(field, old[field]), new: styleText(field, next[field]) })
  if (PLACE.some(differs)) details.push({ aspect: "move", dx: numberOf(next.x) - numberOf(old.x), dy: numberOf(next.y) - numberOf(old.y) })
  if (SIZE.some(differs)) details.push({ aspect: "resize", old: sizeOf(old), new: sizeOf(next) })
  else if (differs(PATH)) details.push({ aspect: "reshape" })
  if (differs(ANGLE)) details.push({ aspect: "rotation", degrees: turned(numberOf(next.angle) - numberOf(old.angle)) })
  const bindings = [...new Set(Object.keys(BINDINGS).filter(differs).map((field) => BINDINGS[field]))]
  if (bindings.length > 0) details.push({ aspect: "binding", fields: bindings })
  if (differs(FRAME)) details.push({ aspect: "frame", old: frameIdOf(old), new: frameIdOf(next) })
  if (differs(IMAGE_FILE)) details.push({ aspect: "image" })
  const others = [...new Set([...Object.keys(old), ...Object.keys(next)])].filter((field) => !KNOWN.has(field) && differs(field))
  if (others.length > 0) details.push({ aspect: "other", fields: others.slice(0, MAX_NAMED_FIELDS).map(capped), more: Math.max(0, others.length - MAX_NAMED_FIELDS) })
  if (differs(ORDER)) details.push({ aspect: "order" })
  return details
}

function frameIdOf(element: Fields): string | null {
  return typeof element[FRAME] === "string" ? capped(element[FRAME]) : null
}

function sizeOf(element: Fields): Size {
  return { width: numberOf(element.width), height: numberOf(element.height) }
}

/** `radians` as whole degrees between -180 and 180. */
function turned(radians: number): number {
  const degrees = Math.round(radians * DEGREES) % TURN
  return degrees > HALF_TURN ? degrees - TURN : degrees <= -HALF_TURN ? degrees + TURN : degrees
}

function styleText(field: string, value: unknown): string {
  return field === "roundness" ? (value ? "round" : "sharp") : valueText(value)
}

function valueText(value: unknown): string {
  return value === undefined || value === null ? "none" : capped(typeof value === "string" ? value : JSON.stringify(value))
}

function sizeText({ width, height }: Size): string {
  return `${rounded(width)} × ${rounded(height)}`
}

function signed(value: number): string {
  return `${value > 0 ? "+" : ""}${rounded(value)}`
}

function rounded(value: number): string {
  return Math.round(value).toLocaleString("en-US")
}

/** Whether two JSON values hold the same. */
function same(a: unknown, b: unknown): boolean {
  if (a === b) return true
  if (!isObject(a) || !isObject(b) || Array.isArray(a) !== Array.isArray(b)) return false
  const keys = Object.keys(a)
  return keys.length === Object.keys(b).length && keys.every((key) => Object.hasOwn(b, key) && same(a[key], b[key]))
}

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null
}
