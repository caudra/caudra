import { Facet, type Extension } from "@codemirror/state"
import { EditorView, ViewPlugin, type PluginValue, type ViewUpdate } from "@codemirror/view"
import { syntaxTree, type HighlightStyle } from "@codemirror/language"
import { highlightTree, tagHighlighter, type Highlighter } from "@lezer/highlight"

import { CHAR_WIDTH, dragScrollTop, layout, lineAt, MAX_COLUMNS, MIN_EDITOR_WIDTH, MINIMAP_WIDTH, ROW_HEIGHT, type Layout } from "./minimap-layout"

const TEXT_ALPHA = 0.6
const SELECTION_ALPHA = 0.3
const DRAGGING = "cm-minimap-dragging"

/** The highlight style whose colors the minimap draws text in. */
export const minimapHighlight = Facet.define<HighlightStyle, HighlightStyle | null>({ combine: styles => styles.at(-1) ?? null })

type Palette = { highlighter: Highlighter; colors: string[] }
type Span = { from: number; to: number; color: string }
type Measured = { layout: Layout; width: number; height: number; pixelRatio: number; foreground: string; selection: string }
type Drag = { pointer: number; startY: number; startScroll: number; layout: Layout }

const palettes = new WeakMap<HighlightStyle, Palette>()

/** A highlighter whose class for a token is the index of its color in `colors`. */
function palette(style: HighlightStyle): Palette {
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

function paintRow(context: CanvasRenderingContext2D, text: string, from: number, spans: Span[], y: number, glyphHeight: number, foreground: string, tabSize: number) {
  let column = 0
  let span = 0
  let runStart = 0
  let runColor: string | null = null
  const flush = (to: number) => {
    if (runColor === null || to <= runStart) return
    context.fillStyle = runColor
    context.fillRect(runStart * CHAR_WIDTH, y, (to - runStart) * CHAR_WIDTH, glyphHeight)
  }
  for (let index = 0; index < text.length && column < MAX_COLUMNS; index++) {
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
  flush(Math.min(column, MAX_COLUMNS))
}

class Minimap implements PluginValue {
  readonly view: EditorView
  readonly root = document.createElement("div")
  readonly canvas = document.createElement("canvas")
  readonly slider = document.createElement("div")
  readonly measure = { key: this, read: () => this.read(), write: (measured: Measured | null) => this.write(measured) }
  placed: Layout | null = null
  painted = ""
  dirty = true
  drag: Drag | null = null

  constructor(view: EditorView) {
    this.view = view
    this.root.className = "cm-minimap"
    this.root.setAttribute("aria-hidden", "true")
    this.slider.className = "cm-minimap-slider"
    this.root.append(this.canvas, this.slider)
    this.root.addEventListener("pointerdown", this.pointerDown)
    this.root.addEventListener("pointermove", this.pointerMove)
    this.root.addEventListener("pointerup", this.pointerEnd)
    this.root.addEventListener("pointercancel", this.pointerEnd)
    this.root.addEventListener("wheel", this.wheel, { passive: false })
    view.scrollDOM.addEventListener("scroll", this.schedule, { passive: true })
    view.dom.append(this.root)
    this.schedule()
  }

  update(update: ViewUpdate) {
    if (update.docChanged || update.selectionSet || syntaxTree(update.state) !== syntaxTree(update.startState)
      || update.state.facet(minimapHighlight) !== update.startState.facet(minimapHighlight)) this.dirty = true
    this.schedule()
  }

  destroy() {
    this.view.scrollDOM.removeEventListener("scroll", this.schedule)
    this.root.remove()
  }

  schedule = () => this.view.requestMeasure(this.measure)

  /** The 0-based, fractional document line at `height` pixels below the document's top. */
  lineAtHeight(height: number): number {
    const block = this.view.lineBlockAtHeight(height)
    const fraction = block.height > 0 ? Math.min(Math.max((height - block.top) / block.height, 0), 1) : 0
    return this.view.state.doc.lineAt(block.from).number - 1 + fraction
  }

  read(): Measured | null {
    const { view, root } = this
    const width = root.clientWidth
    const height = root.clientHeight
    if (!width || !height) return null
    const scroller = view.scrollDOM
    const top = scroller.getBoundingClientRect().top - view.documentTop
    const styles = getComputedStyle(view.dom)
    return {
      layout: layout({
        lineCount: view.state.doc.lines,
        firstLine: this.lineAtHeight(top),
        lastLine: this.lineAtHeight(top + scroller.clientHeight),
        scrollTop: scroller.scrollTop,
        scrollHeight: scroller.scrollHeight,
        clientHeight: scroller.clientHeight,
        mapHeight: height,
      }),
      width, height, pixelRatio: devicePixelRatio, foreground: styles.color, selection: styles.getPropertyValue("--primary").trim(),
    }
  }

  write(measured: Measured | null) {
    if (!measured) return
    const placed = measured.layout
    this.placed = placed
    this.slider.hidden = placed.maxScroll === 0
    this.slider.style.height = `${placed.sliderHeight}px`
    this.slider.style.transform = `translateY(${placed.sliderTop}px)`
    const key = [placed.mapOffset, measured.width, measured.height, measured.pixelRatio, measured.foreground, measured.selection].join(" ")
    if (!this.dirty && key === this.painted) return
    this.dirty = false
    this.painted = key
    this.paint(measured)
  }

  paint({ layout: placed, width, height, pixelRatio, foreground, selection }: Measured) {
    const { canvas, view: { state } } = this
    const pixelWidth = Math.round(width * pixelRatio)
    const pixelHeight = Math.round(height * pixelRatio)
    if (canvas.width !== pixelWidth) canvas.width = pixelWidth
    if (canvas.height !== pixelHeight) canvas.height = pixelHeight
    const context = canvas.getContext("2d")
    if (!context) return
    context.setTransform(pixelRatio, 0, 0, pixelRatio, 0, 0)
    context.clearRect(0, 0, width, height)
    const rowTop = (row: number) => Math.round((row * ROW_HEIGHT - placed.mapOffset) * pixelRatio) / pixelRatio
    context.globalAlpha = SELECTION_ALPHA
    context.fillStyle = selection
    for (const range of state.selection.ranges) {
      if (range.empty) continue
      const first = state.doc.lineAt(range.from).number - 1
      context.fillRect(0, rowTop(first), width, (state.doc.lineAt(range.to).number - first) * ROW_HEIGHT)
    }
    context.globalAlpha = TEXT_ALPHA
    const style = state.facet(minimapHighlight)
    const colors = style && palette(style)
    const tree = syntaxTree(state)
    const glyphHeight = ROW_HEIGHT - 1 / pixelRatio
    for (let row = placed.firstRow; row < placed.lastRow; row++) {
      const line = state.doc.line(row + 1)
      const end = Math.min(line.to, line.from + MAX_COLUMNS)
      const spans: Span[] = []
      if (colors) highlightTree(tree, colors.highlighter, (from, to, classes) => {
        spans.push({ from, to, color: colors.colors[Number(classes.slice(classes.lastIndexOf(" ") + 1))] })
      }, line.from, end)
      paintRow(context, state.doc.sliceString(line.from, end), line.from, spans, rowTop(row), glyphHeight, foreground, state.tabSize)
    }
  }

  pointerDown = (event: PointerEvent) => {
    if (event.button !== 0 || !this.placed) return
    event.preventDefault()
    const { view } = this
    if (event.target === this.slider) {
      this.root.setPointerCapture(event.pointerId)
      this.drag = { pointer: event.pointerId, startY: event.clientY, startScroll: view.scrollDOM.scrollTop, layout: this.placed }
      this.slider.classList.add(DRAGGING)
      return
    }
    const line = lineAt(event.clientY - this.root.getBoundingClientRect().top, this.placed, view.state.doc.lines)
    view.dispatch({ effects: EditorView.scrollIntoView(view.state.doc.line(line).from, { y: "center" }) })
  }

  pointerMove = (event: PointerEvent) => {
    if (this.drag?.pointer !== event.pointerId) return
    this.view.scrollDOM.scrollTop = dragScrollTop(this.drag.startScroll, event.clientY - this.drag.startY, this.drag.layout)
  }

  pointerEnd = (event: PointerEvent) => {
    if (this.drag?.pointer !== event.pointerId) return
    this.drag = null
    this.slider.classList.remove(DRAGGING)
  }

  wheel = (event: WheelEvent) => {
    event.preventDefault()
    const scroller = this.view.scrollDOM
    const unit = event.deltaMode === WheelEvent.DOM_DELTA_LINE ? this.view.defaultLineHeight
      : event.deltaMode === WheelEvent.DOM_DELTA_PAGE ? scroller.clientHeight : 1
    scroller.scrollBy({ top: event.deltaY * unit })
  }
}

const SLIDER = "color-mix(in srgb, var(--foreground) 12%, transparent)"
const SLIDER_ACTIVE = "color-mix(in srgb, var(--foreground) 20%, transparent)"

const theme = EditorView.theme({
  "&": { containerType: "inline-size" },
  ".cm-scroller": { marginRight: `${MINIMAP_WIDTH}px` },
  ".cm-minimap": { position: "absolute", top: 0, right: 0, bottom: 0, width: `${MINIMAP_WIDTH}px`, overflow: "hidden", touchAction: "none", backgroundColor: "var(--background)" },
  ".cm-minimap canvas": { display: "block", width: "100%", height: "100%" },
  ".cm-minimap-slider": { position: "absolute", top: 0, left: 0, right: 0, opacity: 0, backgroundColor: SLIDER, transition: "opacity 0.15s" },
  ".cm-minimap:hover .cm-minimap-slider, .cm-minimap-slider.cm-minimap-dragging": { opacity: 1 },
  ".cm-minimap-slider.cm-minimap-dragging": { backgroundColor: SLIDER_ACTIVE },
  "@media (hover: none)": { ".cm-minimap-slider": { opacity: 1 } },
  [`@container (max-width: ${MIN_EDITOR_WIDTH - 1}px)`]: { ".cm-minimap": { display: "none" }, ".cm-scroller": { marginRight: 0 } },
})

/** A scaled-down view of the file beside the editor: a click shows that line, and dragging
 * its slider or scrolling over it scrolls the editor. */
export const minimap: Extension = [ViewPlugin.fromClass(Minimap), theme]
