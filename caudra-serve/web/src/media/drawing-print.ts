import { isFields, type Fields } from "@/drawing/restore"
import { slidesOf, stepsOf, visibleSlides, type Slide } from "@/drawing/slides"
import type { DrawnSlide } from "./drawing-export"
import { NO_SLIDES, noSuchSlide, NOT_A_DRAWING, NOTES_CUT, slideTitle, tooManyPages, UNREADABLE_SLIDE } from "./drawing-words"

/** Where a slide's notes start the part for the next step. */
export const STEP_MARKER = "[step]"
/** The most pages one print holds, as `MAX_PAGES` in caudra-browser's `deck_export.rs` bounds them. */
export const MAX_PAGES = 200
/** How much taller than its slide a handout page is: the slide on top, its notes below. */
const HANDOUT_HEIGHT = 1.5
/** The most characters of a slide's notes a handout prints, before it cuts them to fit its page. */
export const MAX_NOTES = 4_000
/** A handout's notes in slide heights: a 1080-pixel slide's notes are 30 pixels high. */
const NOTES_FONT = 1 / 36
const NOTES_PADDING = 1 / 30
const NOTES_LINE_HEIGHT = "1.35"
const NOTES_FONT_FAMILY = "system-ui, sans-serif"
const SVG_TYPE = "image/svg+xml"
const PRINT_CLASS = "caudra-print"
const TITLE_CLASS = "caudra-print-title"
const NOTES_CLASS = "caudra-print-notes"
const PAGE_BACKGROUND = { light: "#ffffff", dark: "#121212" } as const
const NOTES_COLOR = { light: "#1b1b1f", dark: "#e3e3e8" } as const

/** What a print of a deck holds, as the export endpoint and `drawing.export` take it: the slides by
 * their number in Present, hidden ones left out; every step of each slide, or only `step`; the theme;
 * and the speaker notes below each slide when `notes` is `handout`. */
export interface PrintOptions {
  slides?: number[]
  steps: boolean
  step?: number
  theme: "light" | "dark"
  notes: "none" | "handout"
  format: "pdf" | "png"
}

/** One page of a print: a slide, by its number in Present, at `step`, null when nothing on it waits
 * for a step, with its title, its size in pixels, and its notes on a handout. `heading` is set on the
 * first page of each slide, which names the slide in the PDF's outline. */
export interface PrintPage {
  id: string
  number: number
  title: string
  step: number | null
  slide: Slide
  width: number
  height: number
  notes: string | null
  heading: boolean
}

/** What a print page tells the driver once it is ready: every page's id, slide, title, step and
 * size, and what its slide draws in place of what it leaves out. */
export type PrintedPage = Pick<PrintPage, "id" | "number" | "title" | "step" | "width" | "height"> & { leftOut: string[] }

/** Opens a slide of a parsed drawing file to draw it at a step, in a theme, as an SVG. */
export type SlideDrawer = (file: Fields, slide: Slide) => (step: number, theme: PrintOptions["theme"]) => Promise<DrawnSlide>

/** The parsed drawing file `text`, or throws when it is none. */
export function deckFile(text: string): Fields {
  let file: unknown
  try {
    file = JSON.parse(text)
  } catch {
    throw new Error(NOT_A_DRAWING)
  }
  if (!isFields(file) || !Array.isArray(file.elements)) throw new Error(NOT_A_DRAWING)
  return file
}

/** The pages a print of `file` holds under `options`, in Present's order. Throws when the drawing
 * has no slide Present shows, `options` names a slide Present does not show, or the print would hold
 * over `MAX_PAGES` pages. */
export function printPages(file: Fields, options: PrintOptions): PrintPage[] {
  const elements = (file.elements as unknown[]).filter(isFields)
  const shown = visibleSlides(slidesOf(elements))
  if (shown.length === 0) throw new Error(NO_SLIDES)
  const numbers = options.slides ?? shown.map((_, index) => index + 1)
  const pages: PrintPage[] = []
  for (const number of numbers) {
    const slide = shown[number - 1]
    if (!Number.isInteger(number) || slide === undefined) throw new Error(noSuchSlide(number, shown.length))
    const steps = stepsOf(elements, slide)
    const drawn = steps === 0 ? [null] : options.steps ? Array.from({ length: steps + 1 }, (_, step) => step) : [Math.min(options.step ?? steps, steps)]
    const width = Math.max(1, Math.round(slide.box.width))
    const height = Math.max(1, Math.round(slide.box.height))
    for (const [index, step] of drawn.entries()) {
      const last = index === drawn.length - 1
      pages.push({
        id: `slide-${number}-${step ?? 0}`,
        number,
        title: slideTitle(slide.name, number - 1),
        step,
        slide,
        width,
        height,
        notes: options.notes === "handout" && last ? handoutNotes(slide.notes) : null,
        heading: index === 0,
      })
    }
    if (pages.length > MAX_PAGES) throw new Error(tooManyPages(MAX_PAGES))
  }
  return pages
}

/** Speaker notes as a handout prints them: each step's part a paragraph, the markers left out, cut
 * to `MAX_NOTES` characters, or null when there are none. */
export function handoutNotes(notes: string | null): string | null {
  const parts = (notes ?? "")
    .split(STEP_MARKER)
    .map((part) => part.trim())
    .filter((part) => part !== "")
  if (parts.length === 0) return null
  const joined = parts.join("\n\n")
  return joined.length > MAX_NOTES ? cutNotes(joined, MAX_NOTES) : joined
}

function cutNotes(notes: string, length: number): string {
  return `${notes.slice(0, length).trimEnd()}${NOTES_CUT}`
}

/** The name of the CSS page a page of `width` by `height` pixels prints on. */
function pageName(width: number, height: number): string {
  return `p${width}x${height}`
}

/** Prints the deck the drawing file `text` holds into `doc`: one section per page, each sized to its
 * slide by a named CSS page, so a PDF takes each slide's own size, with a heading for the outline
 * that only a reader of the PDF's structure sees. Each slide opens once, whatever steps it prints. A
 * handout page is its slide's width and `HANDOUT_HEIGHT` times as tall, its notes below the slide,
 * cut where they would run past the page, so each section prints as one page. The style element
 * carries `nonce` when given. Answers with the pages once every slide decoded. */
export async function printDeck(doc: Document, text: string, options: PrintOptions, draw: SlideDrawer, nonce?: string): Promise<PrintedPage[]> {
  const file = deckFile(text)
  const pages = printPages(file, options)
  const handout = options.notes === "handout"
  const sizes = new Map<string, string>()
  const sections: HTMLElement[] = []
  const printed: PrintedPage[] = []
  let opened = null as { number: number; drawAt: ReturnType<SlideDrawer> } | null
  for (const page of pages) {
    let drawn: DrawnSlide
    try {
      if (opened?.number !== page.number) opened = { number: page.number, drawAt: draw(file, page.slide) }
      drawn = await opened.drawAt(page.step ?? Number.POSITIVE_INFINITY, options.theme)
    } catch (error) {
      throw new Error(`${UNREADABLE_SLIDE} ${page.number} (${page.title}): ${error instanceof Error ? error.message : String(error)}`)
    }
    const { svg, leftOut } = drawn
    const height = handout ? Math.round(page.height * HANDOUT_HEIGHT) : page.height
    const name = pageName(page.width, height)
    sizes.set(name, `${page.width}px ${height}px`)
    sections.push(await printSection(doc, page, svg, name, height, options.theme))
    const { id, number, title, step, width } = page
    printed.push({ id, number, title, step, width, height: page.height, leftOut })
  }
  const style = doc.createElement("style")
  if (nonce) style.nonce = nonce
  style.textContent = printStyle(sizes, options.theme)
  doc.head.append(style)
  doc.body.classList.add(PRINT_CLASS)
  doc.body.replaceChildren(...sections)
  for (const notes of doc.querySelectorAll<HTMLElement>(`.${NOTES_CLASS}`)) fitNotes(notes)
  return printed
}

/** Cuts `notes` that run past their part of the page at the longest length that fits, ending them
 * with `NOTES_CUT`. */
function fitNotes(notes: HTMLElement): void {
  const fits = () => notes.scrollHeight <= notes.clientHeight
  if (fits()) return
  const text = notes.textContent ?? ""
  let [kept, over] = [0, text.length]
  while (over - kept > 1) {
    const middle = Math.floor((kept + over) / 2)
    notes.textContent = cutNotes(text, middle)
    if (fits()) kept = middle
    else over = middle
  }
  notes.textContent = cutNotes(text, kept)
}

async function printSection(doc: Document, page: PrintPage, svg: SVGSVGElement, name: string, height: number, theme: PrintOptions["theme"]): Promise<HTMLElement> {
  const section = doc.createElement("section")
  section.id = page.id
  section.style.setProperty("page", name)
  section.style.width = `${page.width}px`
  section.style.height = `${height}px`
  if (page.heading) {
    const heading = doc.createElement("h1")
    heading.className = TITLE_CLASS
    heading.textContent = page.title
    section.append(heading)
  }
  const image = doc.createElement("img")
  image.alt = page.title
  image.style.width = `${page.width}px`
  image.style.height = `${page.height}px`
  image.src = URL.createObjectURL(new Blob([new XMLSerializer().serializeToString(svg)], { type: SVG_TYPE }))
  section.append(image)
  try {
    await image.decode()
  } finally {
    URL.revokeObjectURL(image.src)
  }
  if (page.notes !== null) {
    const notes = doc.createElement("p")
    notes.className = NOTES_CLASS
    notes.textContent = page.notes
    notes.style.height = `${height - page.height}px`
    notes.style.fontSize = `${Math.round(page.height * NOTES_FONT)}px`
    notes.style.padding = `${Math.round(page.height * NOTES_PADDING)}px`
    notes.style.color = NOTES_COLOR[theme]
    section.append(notes)
  }
  return section
}

function printStyle(sizes: ReadonlyMap<string, string>, theme: PrintOptions["theme"]): string {
  const pages = [...sizes].map(([name, size]) => `@page ${name} { size: ${size}; margin: 0 }`)
  return [
    ...pages,
    `html, body.${PRINT_CLASS} { margin: 0; padding: 0; background: ${PAGE_BACKGROUND[theme]} }`,
    `body.${PRINT_CLASS} section { position: relative; overflow: hidden; break-after: page; break-inside: auto }`,
    `body.${PRINT_CLASS} section:last-child { break-after: auto }`,
    `body.${PRINT_CLASS} img { display: block }`,
    // Chromium leaves a clipped heading out of a PDF's outline and links a positioned one to the
    // first page, so the heading stays in the flow and its margin takes back the pixel it fills.
    `.${TITLE_CLASS} { margin: 0 0 -1px; height: 1px; font-size: 1px; line-height: 1px; overflow: hidden; white-space: nowrap; color: transparent }`,
    `.${NOTES_CLASS} { margin: 0; box-sizing: border-box; overflow: hidden; white-space: pre-wrap; line-height: ${NOTES_LINE_HEIGHT}; font-family: ${NOTES_FONT_FAMILY} }`,
    `@media print { html, body.${PRINT_CLASS} { -webkit-print-color-adjust: exact; print-color-adjust: exact } }`,
  ].join("\n")
}
