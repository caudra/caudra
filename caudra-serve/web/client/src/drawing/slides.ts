import { boxOf, isFields, kindOf, numberOf, type Box, type Fields } from "./restore"

const FRAMES: ReadonlySet<string> = new Set(["frame", "magicframe"])
/** A frame name's slide number: the digits it starts with, as in "1 Intro" or "2. Goals". */
const NUMBERED = /^\s*(\d+)/

/** One frame of a drawing shown as a slide: its id, its name if it has one, and the area it frames. */
export interface Slide {
  id: string
  name: string | null
  box: Box
}

/** The frames of `elements` as slides, in the order Present shows them: frames whose name starts
 * with a number first, by that number, then the rest, each run top to bottom and then left to right.
 * A frame whose id an earlier element holds is left out, as restore renames it. */
export function slidesOf(elements: readonly Fields[]): Slide[] {
  const seen = new Set<unknown>()
  const slides: { slide: Slide; number: number }[] = []
  for (const element of elements) {
    if (seen.has(element.id)) continue
    seen.add(element.id)
    if (element.isDeleted || !FRAMES.has(kindOf(element)) || typeof element.id !== "string") continue
    const name = typeof element.name === "string" ? element.name : null
    const number = Number(name?.match(NUMBERED)?.[1] ?? Number.POSITIVE_INFINITY)
    slides.push({ slide: { id: element.id, name, box: boxOf(element) }, number })
  }
  return slides
    .sort((a, b) => a.number - b.number || a.slide.box.top - b.slide.box.top || a.slide.box.left - b.slide.box.left)
    .map(({ slide }) => slide)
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
  )
  return elements.filter((element) => !element.isDeleted && (shown.has(element.id) || (element.containerId != null && shown.has(element.containerId))))
}

/** The text of a drawing file that holds what `slide` shows of the parsed drawing file `file`, with
 * its background and only the images those elements show, so a slide passes the limits on its own. */
export function slideFile(file: Fields, slide: Slide): string {
  const elements = slideElements(Array.isArray(file.elements) ? file.elements.filter(isFields) : [], slide)
  const shown = new Set(elements.map(({ fileId }) => fileId))
  const files = isFields(file.files) ? Object.fromEntries(Object.entries(file.files).filter(([id]) => shown.has(id))) : {}
  return JSON.stringify({ ...file, elements, files })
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
