import type { EditorState, Extension } from "@codemirror/state"
import { EditorView, ViewPlugin, type PluginValue, type ViewUpdate } from "@codemirror/view"
import { foldedRanges, syntaxTree } from "@codemirror/language"

import { minimapHighlight, MinimapFrame, paintLine, palette, rowTop, type Canvas, type Surface } from "./minimap-frame"
import { MAX_COLUMNS, MIN_EDITOR_WIDTH, MINIMAP_WIDTH, ROW_HEIGHT, rowMap, type FoldedLines, type RowMap } from "./minimap-layout"

const TEXT_ALPHA = 0.6
const SELECTION_ALPHA = 0.3

type Picture = { foreground: string; selection: string; rows: RowMap }

/** A row per line that the editor's folds leave in view. */
function foldRows(state: EditorState): RowMap {
  const { doc } = state
  const folds: FoldedLines[] = []
  foldedRanges(state).between(0, doc.length, (from, to) => { folds.push({ first: doc.lineAt(from).number, last: doc.lineAt(to).number }) })
  return rowMap(doc.lines, folds)
}

/** The editor's own scroller, with a row per document line it shows: a folded range takes one. */
class EditorSurface implements Surface<Picture> {
  readonly view: EditorView
  readonly scroller: HTMLElement
  constructor(view: EditorView) { this.view = view; this.scroller = view.scrollDOM }

  requestMeasure: Surface<Picture>["requestMeasure"] = request => this.view.requestMeasure(request)

  /** The 0-based, fractional row at `height` pixels below the document's top. */
  rowAtHeight(height: number, rows: RowMap): number {
    const block = this.view.lineBlockAtHeight(height)
    const fraction = block.height > 0 ? Math.min(Math.max((height - block.top) / block.height, 0), 1) : 0
    return rows.row(this.view.state.doc.lineAt(block.from).number - 1) + fraction
  }

  read() {
    const { view, scroller } = this
    const top = scroller.getBoundingClientRect().top - view.documentTop
    const styles = getComputedStyle(view.dom)
    const rows = foldRows(view.state)
    const data = { foreground: styles.color, selection: styles.getPropertyValue("--primary").trim(), rows }
    return {
      viewport: {
        lineCount: rows.rows,
        firstLine: this.rowAtHeight(top, rows),
        lastLine: this.rowAtHeight(top + scroller.clientHeight, rows),
        scrollTop: scroller.scrollTop,
        scrollHeight: scroller.scrollHeight,
        clientHeight: scroller.clientHeight,
      },
      key: `${data.foreground} ${data.selection}`,
      data: () => data,
    }
  }

  paint(context: CanvasRenderingContext2D, canvas: Canvas, { foreground, selection, rows }: Picture) {
    const { state } = this.view
    const rowOf = (position: number) => rows.row(state.doc.lineAt(position).number - 1)
    context.globalAlpha = SELECTION_ALPHA
    context.fillStyle = selection
    for (const range of state.selection.ranges) {
      if (range.empty) continue
      const first = rowOf(range.from)
      context.fillRect(0, rowTop(canvas, first), canvas.width, (rowOf(range.to) - first + 1) * ROW_HEIGHT)
    }
    context.globalAlpha = TEXT_ALPHA
    const style = state.facet(minimapHighlight)
    const text = { colors: style && palette(style), foreground, tabSize: state.tabSize, glyphHeight: ROW_HEIGHT - 1 / canvas.pixelRatio }
    const tree = syntaxTree(state)
    for (let row = canvas.layout.firstRow; row < canvas.layout.lastRow; row++) paintLine(context, state.doc, rows.line(row) + 1, tree, 0, rowTop(canvas, row), MAX_COLUMNS, text)
  }

  reveal(row: number) {
    const { view, scroller } = this
    const block = view.lineBlockAt(view.state.doc.line(foldRows(view.state).line(row) + 1).from)
    const documentTop = view.documentTop - scroller.getBoundingClientRect().top + scroller.scrollTop
    scroller.scrollTop = documentTop + block.top + block.height / 2 - scroller.clientHeight / 2
  }

  lineHeight() { return this.view.defaultLineHeight }
}

class Minimap implements PluginValue {
  readonly frame: MinimapFrame<Picture>
  constructor(view: EditorView) { this.frame = new MinimapFrame(new EditorSurface(view), view.dom) }

  update(update: ViewUpdate) {
    if (update.docChanged || update.selectionSet || syntaxTree(update.state) !== syntaxTree(update.startState)
      || foldedRanges(update.state) !== foldedRanges(update.startState)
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

/** A scaled-down view of the file beside the editor, without the lines folds hide: a click
 * anywhere shows that line, and dragging from anywhere or scrolling over it scrolls the editor. */
export const minimap: Extension = [ViewPlugin.fromClass(Minimap), theme]
