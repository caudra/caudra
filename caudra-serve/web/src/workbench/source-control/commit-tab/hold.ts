import { EditorView } from "@codemirror/view"

import { drawnTop } from "#web/diff/anchor"
import { holdDiffMounts } from "#web/diff/mount-queue"

const SLACK = 0.5
/** How far inside the view's edge the anchor is read: past the sticky file row at the top, and a
 * line's height from the bottom. */
const EDGE_DEPTH = 48
const LINE = ".cm-line"
const EDITOR = ".cm-editor"

/** What holds still: a line of a diff, read through its editor, which may draw it anew, else the
 * edge of the scroller's child drawn there that faces the way the page came from. */
type Anchor = { at: number; line: { view: EditorView; pos: number } } | { at: number; element: Element; bottom: boolean }

/** The drawn line of `view` nearest height `y` on screen. CodeMirror draws a gap where it has not
 * drawn lines yet, and replaces the gap when it does, so a gap holds nothing still. */
function nearestLine(view: EditorView, y: number) {
  let nearest: HTMLElement | null = null
  let distance = Infinity
  for (const line of view.contentDOM.querySelectorAll<HTMLElement>(`:scope > ${LINE}`)) {
    const { top, bottom } = line.getBoundingClientRect()
    const away = y < top ? top - y : y >= bottom ? y - bottom : 0
    if (away >= distance) break
    nearest = line
    distance = away
  }
  return nearest
}

/** The scroller's child that holds `node`, a file's section or the commit's header. */
function childOf(scroller: HTMLElement, node: Element) {
  let child: Element | null = node
  while (child && child.parentElement !== scroller) child = child.parentElement
  return child
}

const edge = (element: Element, bottom: boolean) => {
  const box = element.getBoundingClientRect()
  return bottom ? box.bottom : box.top
}

/** Keeps what the page showed before it scrolled still while diffs above and around it draw and
 * measure, which the browser's own anchoring cannot: the diffs' bodies keep it from anchoring
 * on their lines. On each scroll it notes what draws near the edge the page scrolled away from,
 * which was in view already, so diffs coming in at the other edge change only what is new to the
 * eye. After each layout that resizes a section, and after each editor measures, it puts that
 * back before the frame paints, overriding CodeMirror, which holds its own top line instead. A
 * scroll that leaves the anchor in place was such a correction and keeps it. While the pointer
 * holds the scrollbar, the thumb alone places the page and would undo any correction, so no
 * diff mounts and changes a section's height until it lets go. */
export class PageHold {
  private scroller: HTMLElement | null = null
  private anchor: Anchor | null = null
  /** Lets diffs mount again once the pointer lets go of the scrollbar it holds. */
  private dragging: (() => void) | null = null
  private last = 0
  private up = false

  attach(scroller: HTMLElement): () => void {
    const scrolled = (event: Event) => {
      if (event.target !== scroller) return
      const moved = this.drift()
      if (moved !== null && Math.abs(moved) <= SLACK) this.last = scroller.scrollTop
      else this.capture()
    }
    const pressed = (event: PointerEvent) => {
      if (event.target !== scroller || event.offsetX < scroller.clientWidth) return
      this.dragging ??= holdDiffMounts()
      this.anchor = null
    }
    const released = () => {
      if (!this.dragging) return
      this.dragging()
      this.dragging = null
      this.capture()
    }
    const resizes = new ResizeObserver(() => this.restore())
    const observe = () => { for (const child of scroller.children) resizes.observe(child) }
    const children = new MutationObserver(observe)
    this.scroller = scroller
    this.last = scroller.scrollTop
    observe()
    children.observe(scroller, { childList: true })
    document.addEventListener("scroll", scrolled, { capture: true, passive: true })
    scroller.addEventListener("pointerdown", pressed, { passive: true })
    window.addEventListener("pointerup", released, { passive: true })
    window.addEventListener("pointercancel", released, { passive: true })
    this.capture()
    return () => {
      resizes.disconnect()
      children.disconnect()
      document.removeEventListener("scroll", scrolled, { capture: true })
      scroller.removeEventListener("pointerdown", pressed)
      window.removeEventListener("pointerup", released)
      window.removeEventListener("pointercancel", released)
      released()
      this.scroller = null
      this.anchor = null
    }
  }

  restore() {
    const { scroller } = this
    if (!scroller || this.dragging || scroller.clientHeight === 0) return
    const moved = this.drift()
    if (moved === null || Math.abs(moved) <= SLACK) return
    scroller.scrollTop += moved
    this.last = scroller.scrollTop
  }

  private capture() {
    const { scroller } = this
    this.anchor = null
    if (!scroller || this.dragging || scroller.clientHeight === 0) return
    if (scroller.scrollTop !== this.last) this.up = scroller.scrollTop < this.last
    this.last = scroller.scrollTop
    const box = scroller.getBoundingClientRect()
    const top = box.top + scroller.clientTop
    const y = this.up ? top + scroller.clientHeight - EDGE_DEPTH : top + EDGE_DEPTH
    const hit = document.elementFromPoint(box.left + scroller.clientWidth / 2, y)
    if (!hit || hit === scroller || !scroller.contains(hit)) return
    const editor = hit.closest<HTMLElement>(EDITOR)
    const view = editor && EditorView.findFromDOM(editor)
    const line = view && (hit.closest<HTMLElement>(LINE) ?? nearestLine(view, y))
    if (view && line) {
      this.anchor = { at: line.getBoundingClientRect().top, line: { view, pos: view.posAtDOM(line) } }
      return
    }
    const element = childOf(scroller, hit)
    if (element) this.anchor = { at: edge(element, this.up), element, bottom: this.up }
  }

  private drift(): number | null {
    const { anchor } = this
    if (!anchor) return null
    if (!("line" in anchor)) return anchor.element.isConnected ? edge(anchor.element, anchor.bottom) - anchor.at : null
    const { view, pos } = anchor.line
    return view.dom.isConnected && pos <= view.state.doc.length ? drawnTop(view, pos) - anchor.at : null
  }
}
