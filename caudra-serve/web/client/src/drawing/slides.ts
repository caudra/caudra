import { boxOf, containerIdOf, isFields, kindOf, numberOf, type Box, type Fields } from "./restore"
import { MAX_SLIDE_NUMBER, MAX_STEP } from "./slide-limits"

const FRAMES: ReadonlySet<string> = new Set(["frame", "magicframe"])
/** A frame name's slide number: the digits it starts with after any `\s`, as in "1 Intro",
 * "2. Goals" or "1.2 Details", which counts as 1, when the name ends there or goes on with
 * whitespace or one of `.):-–—`. So a leading year numbers a slide, as in "2025 Roadmap", while
 * "3D printing" is unnumbered. */
const NUMBERED = /^\s*(\d+)(?:$|[\s.):\-–—])/
const TRANSITIONS = ["fade", "slide", "zoom", "none"] as const
const BINDINGS = ["startBinding", "endBinding"] as const

export type Transition = (typeof TRANSITIONS)[number]

/** One frame of a drawing shown as a slide: its id, its name if it has one, the area it frames,
 * and the settings its `customData.slide` holds. */
export interface Slide {
  id: string
  name: string | null
  box: Box
  /** The speaker notes. */
  notes: string | null
  /** Whether Present skips the slide. */
  hidden: boolean
  transition: Transition | null
}

/** The frames of `elements` as slides, in the order Present shows them: frames whose name starts
 * with a number first, by that number, then the rest, each run top to bottom and then left to right.
 * A frame whose id an earlier element holds is left out, as restore renames it. Each slide's
 * settings are read from its frame's `customData.slide`, and a value of the wrong kind reads as
 * none: notes that are not a string, a transition Present does not know. */
export function slidesOf(elements: readonly Fields[]): Slide[] {
  const seen = new Set<unknown>()
  const slides: { slide: Slide; number: number }[] = []
  for (const element of elements) {
    if (seen.has(element.id)) continue
    seen.add(element.id)
    if (element.isDeleted || !FRAMES.has(kindOf(element)) || typeof element.id !== "string") continue
    const name = typeof element.name === "string" ? element.name : null
    const { notes, hidden, transition } = settingsOf(element)
    slides.push({
      slide: {
        id: element.id,
        name,
        box: boxOf(element),
        notes: typeof notes === "string" ? notes : null,
        hidden: hidden === true,
        transition: TRANSITIONS.find((known) => known === transition) ?? null,
      },
      number: slideNumber(name) ?? Number.POSITIVE_INFINITY,
    })
  }
  return slides
    .sort((a, b) => a.number - b.number || a.slide.box.top - b.slide.box.top || a.slide.box.left - b.slide.box.left)
    .map(({ slide }) => slide)
}

/** The slide number a frame's name starts with, or null when it starts with none. */
export function slideNumber(name: string | null): number | null {
  const digits = name?.match(NUMBERED)?.[1]
  const number = digits === undefined ? null : Number(digits)
  return number !== null && number <= MAX_SLIDE_NUMBER ? number : null
}

/** The slides Present shows: all but the hidden ones. */
export function visibleSlides(slides: readonly Slide[]): Slide[] {
  return slides.filter(({ hidden }) => !hidden)
}

/** The highest step of what `slide` shows, 0 when nothing on it waits for a step. */
export function stepsOf(elements: readonly Fields[], slide: Slide): number {
  const byId = firstById(elements)
  return shownOnSlide(elements, slide).reduce((steps, element) => Math.max(steps, shownFrom(element, byId)), 0)
}

/** The step at which `element` appears: its `customData.slide.step` when that is a whole number
 * from 1 to `MAX_STEP`, else null for an element that shows from the start. */
export function stepOf(element: Fields): number | null {
  const { step } = settingsOf(element)
  return typeof step === "number" && Number.isInteger(step) && step > 0 && step <= MAX_STEP ? step : null
}

/** The elements of `elements` that `slide` shows: its frame and every element whose area, turned by
 * its angle, overlaps the frame's, whether the frame holds it or not. */
export function slideElements(elements: readonly Fields[], slide: Slide): Fields[] {
  return elements.filter((element) => !element.isDeleted && (element.id === slide.id || overlaps(turnedBox(element), slide.box)))
}

/** The elements `slide`'s picture shows: its frame, the shapes the frame holds, the shapes no frame
 * holds whose area overlaps it, and the labels bound to any of those. A shape another frame holds is
 * clipped at that frame's edge, so it never shows on this slide, whatever its area, and neither does
 * another frame. */
export function shownOnSlide(elements: readonly Fields[], slide: Slide): Fields[] {
  const shown = new Set(
    slideElements(elements, slide)
      .filter((element) => element.id === slide.id || element.frameId === slide.id || (!element.frameId && !element.containerId && !FRAMES.has(kindOf(element))))
      .map(({ id }) => id)
      .filter((id) => typeof id === "string")
  )
  return elements.filter((element) => {
    const container = containerIdOf(element)
    return !element.isDeleted && ((typeof element.id === "string" && shown.has(element.id)) || (container !== null && shown.has(container)))
  })
}

/** What `slide` shows once Present reaches `step`: what `shownOnSlide` shows but the elements whose
 * step comes later. An element without a step always shows, and a label shows with its container.
 * An arrow without a step of its own shows with the latest of the elements its ends are bound to,
 * so it never points at nothing. */
export function shownAtStep(elements: readonly Fields[], slide: Slide, step: number): Fields[] {
  const byId = firstById(elements)
  return shownOnSlide(elements, slide).filter((element) => shownFrom(element, byId) <= step)
}

/** The step from which each element of the drawing whose elements are `elements` shows, as
 * `shownAtStep` and `slideFile` read it. */
export function stepShownFrom(elements: readonly Fields[]): (element: Fields) => number {
  const byId = firstById(elements)
  return (element) => shownFrom(element, byId)
}

/** The parsed drawing file that holds what `slide` shows of the parsed drawing file `file`, with its
 * background and only the images those elements show, so a slide passes the limits on its own. With
 * `step`, it leaves out the elements whose step comes later. */
export function slideScene(file: Fields, slide: Slide, step = Number.POSITIVE_INFINITY): Fields {
  const all = Array.isArray(file.elements) ? file.elements.filter(isFields) : []
  const byId = firstById(all)
  const elements = slideElements(all, slide).filter((element) => shownFrom(element, byId) <= step)
  const shown = new Set(elements.map(({ fileId }) => fileId))
  const files = isFields(file.files) ? Object.fromEntries(Object.entries(file.files).filter(([id]) => shown.has(id))) : {}
  return { ...file, elements, files }
}

/** The text of `slideScene`. */
export function slideFile(file: Fields, slide: Slide, step?: number): string {
  return JSON.stringify(slideScene(file, slide, step))
}

/** The upright area that holds `element`'s box turned by its angle about the box's centre, as the
 * editor turns it. */
export function turnedBox(element: Fields): Box {
  const box = boxOf(element)
  const angle = numberOf(element.angle)
  if (angle === 0) return box
  const [cos, sin] = [Math.abs(Math.cos(angle)), Math.abs(Math.sin(angle))]
  const width = box.width * cos + box.height * sin
  const height = box.width * sin + box.height * cos
  return { ...box, left: box.left + (box.width - width) / 2, top: box.top + (box.height - height) / 2, width, height }
}

function overlaps(a: Box, b: Box): boolean {
  return a.left <= b.left + b.width && b.left <= a.left + a.width && a.top <= b.top + b.height && b.top <= a.top + a.height
}

function settingsOf(element: Fields): Fields {
  const custom = element.customData
  return isFields(custom) && isFields(custom.slide) ? custom.slide : {}
}

/** The step from which `element` shows, 0 for none: its container's for a label, else its own, and
 * for an arrow without one, the latest of the elements its ends are bound to. */
function shownFrom(element: Fields, byId: ReadonlyMap<string, Fields>): number {
  const owner = ownerOf(element, byId)
  const own = stepOf(owner)
  if (own !== null || kindOf(owner) !== "arrow") return own ?? 0
  return BINDINGS.reduce((latest, key) => {
    const binding = owner[key]
    const bound = isFields(binding) && typeof binding.elementId === "string" ? byId.get(binding.elementId) : undefined
    return bound === undefined || bound.isDeleted ? latest : Math.max(latest, stepOf(ownerOf(bound, byId)) ?? 0)
  }, 0)
}

/** The element whose step `element` goes by: its container for a label, else itself. */
function ownerOf(element: Fields, byId: ReadonlyMap<string, Fields>): Fields {
  const container = containerIdOf(element)
  return (container !== null && byId.get(container)) || element
}

/** The first element holding each id, which keeps it when restore renames the rest. */
function firstById(elements: readonly Fields[]): Map<string, Fields> {
  const byId = new Map<string, Fields>()
  for (const element of elements) if (typeof element.id === "string" && !byId.has(element.id)) byId.set(element.id, element)
  return byId
}
