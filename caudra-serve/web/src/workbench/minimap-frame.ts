import { Facet, type Text } from "@codemirror/state"
import type { HighlightStyle } from "@codemirror/language"
import type { Tree } from "@lezer/common"
import { highlightTree, tagHighlighter, type Highlighter } from "@lezer/highlight"

import { CHAR_WIDTH, dragScrollTop, layout, lineAt, MINIMAP_WIDTH, ROW_HEIGHT, type Layout, type Viewport } from "./minimap-layout"
import "./minimap.css"

const DRAGGING = "cm-minimap-dragging"
/** How far, in CSS pixels, a press on the slider may move and still count as a click. */
const CLICK_SLOP = 3

export type Palette = { highlighter: Highlighter; colors: string[] }
type Span = { from: number; to: number; color: string }

/** What a surface measured for one paint: `key` changes whenever the picture would, and `data`
 * gathers what to paint for the rows laid out, still in the read phase. */
export type Reading<T> = { viewport: Omit<Viewport, "mapHeight">; key: string; data: (layout: Layout) => T }
/** The canvas a surface paints on, in CSS pixels. */
export type Canvas = { layout: Layout; width: number; height: number; pixelRatio: number }
type Measured<T> = Canvas & { lineCount: number; key: string; data: T }
type MeasureRequest<R> = { key: unknown; read: () => R; write: (measured: R) => void }
type Drag = { pointer: number; startY: number; startScroll: number; layout: Layout; moved: boolean }

/** What a minimap draws and scrolls. */
export interface Surface<T> {
  readonly scroller: HTMLElement
  /** Runs `request`'s read, then its write, with the host's other layout reads and writes. */
  requestMeasure(request: MeasureRequest<Measured<T> | null>): void
  read(): Reading<T> | null
  paint(context: CanvasRenderingContext2D, canvas: Canvas, data: T): void
  /** Scrolls 0-based row `row` of the viewport's rows to the middle before it returns. */
  reveal(row: number): void
  lineHeight(): number
}

/** The highlight style whose colors a minimap draws text in. */
export const minimapHighlight = Facet.define<HighlightStyle, HighlightStyle | null>({ combine: styles => styles.at(-1) ?? null })

const palettes = new WeakMap<HighlightStyle, Palette>()

/** A highlighter whose class for a token is the index of its color in `colors`. */
export function palette(style: HighlightStyle): Palette {
  let found = palettes.get(style)
  if (!found) {
    const colored = style.specs.filter(spec => typeof spec.color === "string")
    found = {
      highlighter: tagHighlighter(colored.map((spec, index) => ({ tag: spec.tag, class: String(index) }))),
      colors: colored.map(spec => spec.color as string),
    }
    palettes.set(style, found)
  }
  return found
}

/** The canvas y of row `row`, which may be fractional, snapped to a device pixel. */
export const rowTop = ({ layout: { mapOffset }, pixelRatio }: Canvas, row: number) => Math.round((row * ROW_HEIGHT - mapOffset) * pixelRatio) / pixelRatio

function paintRow(context: CanvasRenderingContext2D, text: string, from: number, spans: Span[], x: number, y: number, glyphHeight: number, foreground: string, tabSize: number, columns: number) {
  let column = 0
  let span = 0
  let runStart = 0
  let runColor: string | null = null
  const flush = (to: number) => {
    if (runColor === null || to <= runStart) return
    context.fillStyle = runColor
    context.fillRect(x + runStart * CHAR_WIDTH, y, (to - runStart) * CHAR_WIDTH, glyphHeight)
  }
  for (let index = 0; index < text.length && column < columns; index++) {
    const char = text[index]
    let color: string | null = null
    if (char !== " " && char !== "\t") {
      const position = from + index
      while (span < spans.length && spans[span].to <= position) span++
      color = span < spans.length && spans[span].from <= position ? spans[span].color : foreground
    }
    if (color !== runColor) {
      flush(column)
      runStart = column
      runColor = color
    }
    column += char === "\t" ? tabSize - (column % tabSize) : 1
  }
  flush(Math.min(column, columns))
}

export type TextStyle = { colors: Palette | null; foreground: string; tabSize: number; glyphHeight: number }

/** Line `number` of `doc` in its syntax colors from `tree`, up to `columns` columns from `x`. */
export function paintLine(context: CanvasRenderingContext2D, doc: Text, number: number, tree: Tree | null, x: number, y: number, columns: number, { colors, foreground, tabSize, glyphHeight }: TextStyle) {
  const line = doc.line(number)
  const end = Math.min(line.to, line.from + columns)
  const spans: Span[] = []
  if (colors && tree) highlightTree(tree, colors.highlighter, (from, to, classes) => {
    spans.push({ from, to, color: colors.colors[Number(classes.slice(classes.lastIndexOf(" ") + 1))] })
  }, line.from, end)
  paintRow(context, doc.sliceString(line.from, end), line.from, spans, x, y, glyphHeight, foreground, tabSize, columns)
}

/** A minimap's canvas and slider over `surface`: a click anywhere shows that row, and dragging
 * from anywhere or scrolling over the map scrolls the surface. */
export class MinimapFrame<T> {
  readonly surface: Surface<T>
  readonly root = document.createElement("div")
  readonly canvas = document.createElement("canvas")
  readonly slider = document.createElement("div")
  readonly measure = { key: this, read: () => this.read(), write: (measured: Measured<T> | null) => this.write(measured) }
  placed: Layout | null = null
  lineCount = 0
  painted = ""
  dirty = true
  drag: Drag | null = null

  constructor(surface: Surface<T>, parent: HTMLElement) {
    this.surface = surface
    this.root.className = "cm-minimap"
    this.root.style.width = `${MINIMAP_WIDTH}px`
    this.root.setAttribute("aria-hidden", "true")
    this.slider.className = "cm-minimap-slider"
    this.root.append(this.canvas, this.slider)
    this.root.addEventListener("pointerdown", this.pointerDown)
    this.root.addEventListener("pointermove", this.pointerMove)
    this.root.addEventListener("pointerup", this.pointerEnd)
    this.root.addEventListener("pointercancel", this.pointerEnd)
    this.root.addEventListener("wheel", this.wheel, { passive: false })
    surface.scroller.addEventListener("scroll", this.schedule, { passive: true })
    parent.append(this.root)
    this.schedule()
  }

  destroy() {
    this.surface.scroller.removeEventListener("scroll", this.schedule)
    this.root.remove()
  }

  schedule = () => this.surface.requestMeasure(this.measure)

  /** Repaints at the next measure even where nothing it reads moved. */
  invalidate() { this.dirty = true }

  read(): Measured<T> | null {
    const width = this.root.clientWidth
    const height = this.root.clientHeight
    if (!width || !height) return null
    const reading = this.surface.read()
    if (!reading) return null
    const placed = layout({ ...reading.viewport, mapHeight: height })
    return { layout: placed, width, height, pixelRatio: devicePixelRatio, lineCount: reading.viewport.lineCount, key: reading.key, data: reading.data(placed) }
  }

  write(measured: Measured<T> | null) {
    if (!measured) return
    const placed = measured.layout
    this.placed = placed
    if (this.lineCount !== measured.lineCount) {
      this.lineCount = measured.lineCount
      this.root.dataset.rows = String(measured.lineCount)
    }
    this.slider.hidden = placed.maxScroll === 0
    this.slider.style.height = `${placed.sliderHeight}px`
    this.slider.style.transform = `translateY(${placed.sliderTop}px)`
    const key = [placed.mapOffset, measured.width, measured.height, measured.pixelRatio, measured.key].join(" ")
    if (!this.dirty && key === this.painted) return
    this.dirty = false
    this.painted = key
    this.paint(measured)
  }

  paint(measured: Measured<T>) {
    const { canvas } = this
    const { width, height, pixelRatio } = measured
    const pixelWidth = Math.round(width * pixelRatio)
    const pixelHeight = Math.round(height * pixelRatio)
    if (canvas.width !== pixelWidth) canvas.width = pixelWidth
    if (canvas.height !== pixelHeight) canvas.height = pixelHeight
    const context = canvas.getContext("2d")
    if (!context) return
    context.setTransform(pixelRatio, 0, 0, pixelRatio, 0, 0)
    context.clearRect(0, 0, width, height)
    this.surface.paint(context, measured, measured.data)
  }

  /** Shows the row drawn at `clientY` as `placed` lays the rows out. */
  revealAt(clientY: number, placed: Layout) {
    this.surface.reveal(lineAt(clientY - this.root.getBoundingClientRect().top, placed, this.lineCount) - 1)
  }

  pointerDown = (event: PointerEvent) => {
    if (event.button !== 0 || !this.placed) return
    event.preventDefault()
    const onSlider = event.target === this.slider
    if (!onSlider) this.revealAt(event.clientY, this.placed)
    this.root.setPointerCapture(event.pointerId)
    this.drag = { pointer: event.pointerId, startY: event.clientY, startScroll: this.surface.scroller.scrollTop, layout: this.placed, moved: !onSlider }
    this.slider.classList.add(DRAGGING)
  }

  pointerMove = (event: PointerEvent) => {
    const { drag } = this
    if (drag?.pointer !== event.pointerId) return
    const delta = event.clientY - drag.startY
    if (!drag.moved && Math.abs(delta) <= CLICK_SLOP) return
    drag.moved = true
    this.surface.scroller.scrollTop = dragScrollTop(drag.startScroll, delta, drag.layout)
  }

  pointerEnd = (event: PointerEvent) => {
    const { drag } = this
    if (drag?.pointer !== event.pointerId) return
    this.drag = null
    this.slider.classList.remove(DRAGGING)
    if (!drag.moved && event.type === "pointerup") this.revealAt(drag.startY, drag.layout)
  }

  wheel = (event: WheelEvent) => {
    event.preventDefault()
    const { scroller } = this.surface
    const unit = event.deltaMode === WheelEvent.DOM_DELTA_LINE ? this.surface.lineHeight()
      : event.deltaMode === WheelEvent.DOM_DELTA_PAGE ? scroller.clientHeight : 1
    scroller.scrollBy({ top: event.deltaY * unit })
  }
}
