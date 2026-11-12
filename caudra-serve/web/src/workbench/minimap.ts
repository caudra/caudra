import type { Extension } from "@codemirror/state"
import { EditorView, ViewPlugin, type PluginValue, type ViewUpdate } from "@codemirror/view"
import { syntaxTree } from "@codemirror/language"

import { minimapHighlight, MinimapFrame, paintLine, palette, rowTop, type Canvas, type Surface } from "./minimap-frame"
import { MAX_COLUMNS, MIN_EDITOR_WIDTH, MINIMAP_WIDTH, ROW_HEIGHT } from "./minimap-layout"

const TEXT_ALPHA = 0.6
const SELECTION_ALPHA = 0.3

type Colors = { foreground: string; selection: string }

/** The editor's own scroller, with a row per document line. */
class EditorSurface implements Surface<Colors> {
  readonly view: EditorView
  readonly scroller: HTMLElement
  constructor(view: EditorView) { this.view = view; this.scroller = view.scrollDOM }

  requestMeasure: Surface<Colors>["requestMeasure"] = request => this.view.requestMeasure(request)

  /** The 0-based, fractional document line at `height` pixels below the document's top. */
  lineAtHeight(height: number): number {
    const block = this.view.lineBlockAtHeight(height)
    const fraction = block.height > 0 ? Math.min(Math.max((height - block.top) / block.height, 0), 1) : 0
    return this.view.state.doc.lineAt(block.from).number - 1 + fraction
  }

  read() {
    const { view, scroller } = this
    const top = scroller.getBoundingClientRect().top - view.documentTop
    const styles = getComputedStyle(view.dom)
    const data = { foreground: styles.color, selection: styles.getPropertyValue("--primary").trim() }
    return {
      viewport: {
        lineCount: view.state.doc.lines,
        firstLine: this.lineAtHeight(top),
        lastLine: this.lineAtHeight(top + scroller.clientHeight),
        scrollTop: scroller.scrollTop,
        scrollHeight: scroller.scrollHeight,
        clientHeight: scroller.clientHeight,
      },
      key: `${data.foreground} ${data.selection}`,
      data: () => data,
    }
  }

  paint(context: CanvasRenderingContext2D, canvas: Canvas, { foreground, selection }: Colors) {
    const { state } = this.view
    context.globalAlpha = SELECTION_ALPHA
    context.fillStyle = selection
    for (const range of state.selection.ranges) {
      if (range.empty) continue
      const first = state.doc.lineAt(range.from).number - 1
      context.fillRect(0, rowTop(canvas, first), canvas.width, (state.doc.lineAt(range.to).number - first) * ROW_HEIGHT)
    }
    context.globalAlpha = TEXT_ALPHA
    const style = state.facet(minimapHighlight)
    const text = { colors: style && palette(style), foreground, tabSize: state.tabSize, glyphHeight: ROW_HEIGHT - 1 / canvas.pixelRatio }
    const tree = syntaxTree(state)
    for (let row = canvas.layout.firstRow; row < canvas.layout.lastRow; row++) paintLine(context, state.doc, row + 1, tree, 0, rowTop(canvas, row), MAX_COLUMNS, text)
  }

  reveal(row: number) {
    const { view } = this
    view.dispatch({ effects: EditorView.scrollIntoView(view.state.doc.line(row + 1).from, { y: "center" }) })
  }

  lineHeight() { return this.view.defaultLineHeight }
}

class Minimap implements PluginValue {
  readonly frame: MinimapFrame<Colors>
  constructor(view: EditorView) { this.frame = new MinimapFrame(new EditorSurface(view), view.dom) }

  update(update: ViewUpdate) {
    if (update.docChanged || update.selectionSet || syntaxTree(update.state) !== syntaxTree(update.startState)
      || update.state.facet(minimapHighlight) !== update.startState.facet(minimapHighlight)) this.frame.invalidate()
    this.frame.schedule()
  }

  destroy() { this.frame.destroy() }
}

const theme = EditorView.theme({
  "&": { containerType: "inline-size" },
  ".cm-scroller, .cm-panels": { marginRight: `${MINIMAP_WIDTH}px` },
  ".cm-minimap": { position: "absolute", top: 0, right: 0, bottom: 0 },
  [`@container (max-width: ${MIN_EDITOR_WIDTH - 1}px)`]: { ".cm-minimap": { display: "none" }, ".cm-scroller, .cm-panels": { marginRight: 0 } },
})

/** A scaled-down view of the file beside the editor: a click shows that line, and dragging
 * its slider or scrolling over it scrolls the editor. */
export const minimap: Extension = [ViewPlugin.fromClass(Minimap), theme]
