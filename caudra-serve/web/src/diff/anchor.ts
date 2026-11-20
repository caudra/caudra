import type { Extension, Transaction } from "@codemirror/state"
import { createContext } from "react"
import { EditorView, type ViewUpdate } from "@codemirror/view"

import { align, setsSpacers, textTop } from "./align"
import type { Alignment, Side } from "./model"

/** Below this, a line stands where it stood. */
const SLACK = 0.5
const SCROLLS = /auto|scroll/
const LINE = ".cm-line"
/** CodeMirror's own requests to scroll carry a value of this class, whose effect type it keeps private. */
const SCROLL_TARGET = (EditorView.scrollIntoView(0).value as object).constructor

type Views = Record<Side, EditorView | null>

/** A page that holds what it shows still itself, told each time a diff on it measures. */
export type PageHolder = { restore(): void }
/** Set where the page around a diff holds what it shows, so the diff only lines up its sides. */
export const PageHeld = createContext<PageHolder | null>(null)

/** A new-side line and how far below the scroller's top it draws. */
type Anchor = { pos: number; offset: number }

const scrollsIntoView = (transaction: Transaction) => transaction.scrollIntoView || transaction.effects.some(effect => effect.value instanceof SCROLL_TARGET)

function scrollParent(host: HTMLElement): HTMLElement {
  for (let node: HTMLElement | null = host; node; node = node.parentElement) if (SCROLLS.test(getComputedStyle(node).overflowY)) return node
  return document.documentElement
}

const visibleTop = (scroller: HTMLElement) => scroller === document.documentElement ? 0 : scroller.getBoundingClientRect().top + scroller.clientTop

/** Where line `pos` draws on screen, or where CodeMirror's heights put it while it draws a gap
 * there. */
export function drawnTop(view: EditorView, pos: number) {
  if (pos >= view.viewport.from && pos <= view.viewport.to) {
    const { node } = view.domAtPos(pos)
    const line = (node instanceof Element ? node : node.parentElement)?.closest(LINE)
    if (line) return line.getBoundingClientRect().top
  }
  return view.documentTop + textTop(view, pos)
}

/** Keeps what a diff shows still while CodeMirror measures rows it had only estimated. Each
 * editor of a split diff corrects the scroller they share by itself, and only once focused or
 * under the wheel, so a change in height was corrected never, once or twice. This notes where
 * a line on screen draws on each scroll, before the editors measure, and after any of them
 * changes height puts that line back, lining the split sides up first. It reads the screen, not
 * CodeMirror's heights, which asking for would measure at once and which new spacers leave
 * estimated until the next measure. */
export class ScrollAnchor {
  private scroller: HTMLElement | null = null
  private host: HTMLElement | null = null
  /** Set while the pointer holds the scroller's scrollbar, whose thumb alone then places it. */
  private dragging = false
  private anchor: Anchor | null = null
  private holder: PageHolder | null = null
  /** Set while CodeMirror scrolls to a target of its own, until the scroll it makes. */
  private released = false
  private queued = false
  private unaligned = false
  private readonly views: () => Views
  private readonly alignment: () => Alignment | null
  readonly extension: Extension = EditorView.updateListener.of(update => this.updated(update))

  constructor(views: () => Views, alignment: () => Alignment | null) {
    this.views = views
    this.alignment = alignment
  }

  /** Follows the scroller around `host` until the returned function runs. Listening on the
   * document while capturing runs before CodeMirror's own listener on the scroller, which
   * measures at once. While the pointer holds the scrollbar, nothing moves the scroller but the
   * thumb, which would undo any correction at its next move: the browser's own anchoring stops
   * too, and content that changes height above the view moves it once. */
  attach(host: HTMLElement) {
    const scroller = scrollParent(host)
    const scrolled = (event: Event) => {
      if (event.target === scroller || (event.target === document && scroller === document.documentElement)) this.capture()
    }
    const pressed = (event: PointerEvent) => {
      if (event.target !== scroller || event.offsetX < scroller.clientWidth) return
      this.dragging = true
      this.anchor = null
      scroller.style.overflowAnchor = "none"
    }
    const released = () => {
      if (!this.dragging) return
      this.dragging = false
      scroller.style.overflowAnchor = ""
      this.capture()
    }
    this.scroller = scroller
    this.host = host
    document.addEventListener("scroll", scrolled, { capture: true, passive: true })
    document.addEventListener("pointerdown", pressed, { capture: true, passive: true })
    window.addEventListener("pointerup", released, { passive: true })
    window.addEventListener("pointercancel", released, { passive: true })
    this.capture()
    return () => {
      document.removeEventListener("scroll", scrolled, { capture: true })
      document.removeEventListener("pointerdown", pressed, { capture: true })
      window.removeEventListener("pointerup", released)
      window.removeEventListener("pointercancel", released)
      released()
      this.scroller = null
      this.host = null
      this.anchor = null
    }
  }

  /** Leaves holding the page to `holder` until the returned function runs, telling it whenever
   * the diff measures. */
  holdBy(holder: PageHolder) {
    this.holder = holder
    return () => { this.holder = null }
  }

  /** Pads the sides of a wrapped split diff so its paired lines start level. */
  align() {
    const { old, new: next } = this.views()
    const alignment = this.alignment()
    if (old && next && alignment) align({ old, new: next }, alignment)
  }

  /** Notes the first new-side line starting in view that both sides have measured, or failing
   * one, the lowest line starting in view, which is the nearest to them. Only the diff at the
   * scroller's visible top notes one, so of the diffs a page stacks one corrects it at most. */
  private capture() {
    this.released = false
    this.anchor = null
    const view = this.views().new
    if (!view || !this.scroller || !this.host || this.dragging) return
    const top = visibleTop(this.scroller)
    const host = this.host.getBoundingClientRect()
    if (host.top > top || host.bottom <= top) return
    const bottom = top + this.scroller.clientHeight
    const measured = this.measuredFrom(view)
    for (const line of view.contentDOM.querySelectorAll(`:scope > ${LINE}`)) {
      const at = line.getBoundingClientRect().top
      if (at >= bottom) return
      if (at < top) continue
      this.anchor = { pos: view.posAtDOM(line), offset: at - top }
      if (this.anchor.pos >= measured) return
    }
  }

  /** Where the first new-side line starts that both sides draw, and so have measured, along with
   * its pair. Rows above it may still change when CodeMirror measures what it had estimated. */
  private measuredFrom(view: EditorView) {
    const old = this.views().old
    const anchors = this.alignment()?.anchors
    if (!old || !anchors) return view.viewport.from
    const first = view.state.doc.lineAt(view.viewport.from).number
    const oldFirst = old.state.doc.lineAt(old.viewport.from).number
    let low = 0
    for (let high = anchors.length; low < high;) {
      const middle = (low + high) >> 1
      if (anchors[middle].old >= oldFirst && anchors[middle].new >= first) high = middle
      else low = middle + 1
    }
    const line = anchors[low]?.new ?? first
    return line > view.state.doc.lines ? view.state.doc.length : view.state.doc.line(line).from
  }

  /** Runs after the update in a microtask, before the frame paints: one editor's update can run
   * inside the other's, which then refuses the spacers `align` dispatches. */
  private updated(update: ViewUpdate) {
    if (update.docChanged || update.transactions.some(scrollsIntoView)) {
      this.released = true
      return
    }
    if (!update.heightChanged && !update.geometryChanged && !update.viewportChanged) return
    this.unaligned ||= !setsSpacers(update)
    if (this.queued) return
    this.queued = true
    queueMicrotask(() => {
      this.queued = false
      if (this.unaligned) this.align()
      this.unaligned = false
      if (this.holder) this.holder.restore()
      else this.restore()
    })
  }

  private restore() {
    const view = this.views().new
    const { scroller, anchor } = this
    if (!view || !scroller || !anchor || this.released || anchor.pos > view.state.doc.length) return
    const drift = drawnTop(view, anchor.pos) - visibleTop(scroller) - anchor.offset
    if (Math.abs(drift) > SLACK) scroller.scrollTop += drift
  }
}
