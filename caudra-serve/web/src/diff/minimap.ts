import type { Extension, Text } from "@codemirror/state"
import { BlockType, EditorView } from "@codemirror/view"
import { syntaxTree } from "@codemirror/language"
import type { Tree } from "@lezer/common"

import { minimapHighlight, MinimapFrame, paintLine, palette, rowTop, type Canvas, type Palette, type Surface } from "#web/workbench/minimap-frame"
import { CHAR_WIDTH, MAX_COLUMNS, MIN_EDITOR_WIDTH, pixelViewport, ROW_HEIGHT, type Layout } from "#web/workbench/minimap-layout"
import { deletedLines, isSeparator } from "./editor"
import type { LazySyntax } from "./lazy-syntax"
import type { DiffModel, LineKind, Side } from "./model"

const TEXT_ALPHA = 0.6
const BAND_ALPHA = 0.35
const SEPARATOR_ALPHA = 0.12
const BANDS = ["added", "removed", "moved"] as const
const SPLIT_COLUMNS = MAX_COLUMNS / 2

/** The color of the band behind each kind of line that has one. */
type Colors = { foreground: string; bands: Partial<Record<LineKind, string>> }
type Data = Colors & { lineHeight: number; tabSize: number; syntax: Palette | null; strokes: Stroke[] }

/** The old text the unified view draws its deleted lines from. */
export type OldDoc = { doc: Text; syntax: LazySyntax | null }
/** The diff a minimap draws: the old view only when split, and the old text only when unified. */
export type DiffSource = { views: Record<Side, EditorView | null>; model: DiffModel; old: OldDoc | null }

/** One thing the minimap draws, in pixels of the scroller's content. */
export type Stroke = {
  top: number
  height: number
  /** The first column, in characters from the minimap's left edge. */
  column: number
  columns: number
  kind: LineKind | "separator" | null
  line: { doc: Text; number: number; tree: Tree | null } | null
}

/** What the minimap draws between `from` and `to`, given where each editor's document starts
 * in the scroller's content: lines with their kind, deleted lines spread over their block, and
 * hunk headers and folds as separators. A split diff draws the old side in the left half. */
export function strokes({ views, model, old }: DiffSource, offsets: Record<Side, number>, from: number, to: number): Stroke[] {
  const lanes = views.old ? [{ side: "old" as const, column: 0 }, { side: "new" as const, column: SPLIT_COLUMNS }] : [{ side: "new" as const, column: 0 }]
  const columns = views.old ? SPLIT_COLUMNS : MAX_COLUMNS
  const drawn: Stroke[] = []
  for (const { side, column } of lanes) {
    const view = views[side]
    if (!view) continue
    const { doc } = view.state
    const tree = syntaxTree(view.state)
    const offset = offsets[side]
    let pos = view.lineBlockAtHeight(from - offset).from
    while (pos <= doc.length) {
      const block = view.lineBlockAt(pos)
      if (block.top + offset >= to) break
      for (const part of Array.isArray(block.type) ? block.type : [block]) {
        const top = part.top + offset
        if (top + part.height <= from || top >= to) continue
        const deleted = deletedLines(part.widget)
        if (part.type === BlockType.Text) {
          const number = doc.lineAt(part.from).number
          drawn.push({ top, height: part.height, column, columns, kind: model.kinds[side].get(number) ?? null, line: { doc, number, tree } })
        } else if (deleted && old) {
          const height = part.height / (deleted.end - deleted.start)
          for (let number = deleted.start; number < deleted.end; number++) {
            drawn.push({ top: top + (number - deleted.start) * height, height, column, columns, kind: model.kinds.old.get(number) ?? "removed", line: { doc: old.doc, number, tree: old.syntax?.upTo(old.doc.line(number).to) ?? null } })
          }
        } else if (isSeparator(part.widget)) drawn.push({ top, height: part.height, column, columns, kind: "separator", line: null })
      }
      pos = block.to + 1
    }
  }
  return drawn
}

/** The diff's scroller, its content drawn at `ROW_HEIGHT` pixels per row of text. */
class DiffSurface implements Surface<Data> {
  readonly scroller: HTMLElement
  readonly source: () => DiffSource
  constructor(scroller: HTMLElement, source: () => DiffSource) { this.scroller = scroller; this.source = source }

  requestMeasure: Surface<Data>["requestMeasure"] = request => this.source().views.new?.requestMeasure(request)

  read() {
    const { views } = this.source()
    if (!views.new) return null
    const { scroller } = this
    const { state, defaultLineHeight: lineHeight } = views.new
    const style = state.facet(minimapHighlight)
    const contentTop = scroller.getBoundingClientRect().top - scroller.scrollTop
    const offsets = { old: views.old ? views.old.documentTop - contentTop : 0, new: views.new.documentTop - contentTop }
    const styles = getComputedStyle(scroller)
    const colors: Colors = {
      foreground: getComputedStyle(views.new.contentDOM).color,
      bands: Object.fromEntries(BANDS.map(kind => [kind, styles.getPropertyValue(`--dv-${kind}-base`).trim()])),
    }
    return {
      viewport: pixelViewport(scroller, lineHeight),
      key: [lineHeight, offsets.old, offsets.new, colors.foreground, ...Object.values(colors.bands)].join(" "),
      data: ({ firstRow, lastRow }: Layout) => ({
        ...colors, lineHeight, tabSize: state.tabSize, syntax: style && palette(style),
        strokes: strokes(this.source(), offsets, firstRow * lineHeight, lastRow * lineHeight),
      }),
    }
  }

  paint(context: CanvasRenderingContext2D, canvas: Canvas, { foreground, bands, lineHeight, tabSize, syntax, strokes }: Data) {
    const text = { colors: syntax, foreground, tabSize, glyphHeight: ROW_HEIGHT - 1 / canvas.pixelRatio }
    const scale = ROW_HEIGHT / lineHeight
    for (const { top, height, column, columns, kind, line } of strokes) {
      const y = rowTop(canvas, top / lineHeight)
      const band = kind === "separator" ? foreground : kind && bands[kind]
      if (band) {
        context.globalAlpha = kind === "separator" ? SEPARATOR_ALPHA : BAND_ALPHA
        context.fillStyle = band
        context.fillRect(column * CHAR_WIDTH, y, columns * CHAR_WIDTH, height * scale)
      }
      if (!line) continue
      context.globalAlpha = TEXT_ALPHA
      paintLine(context, line.doc, line.number, line.tree, column * CHAR_WIDTH, y, columns, text)
    }
  }

  reveal(row: number) {
    const lineHeight = this.lineHeight()
    this.scroller.scrollTo({ top: (row + 0.5) * lineHeight - this.scroller.clientHeight / 2 })
  }

  lineHeight() { return this.source().views.new?.defaultLineHeight ?? 0 }
}

/** A minimap at the end of `parent`, beside the diff's scroller `body`, hidden while `parent`
 * is too narrow for one. */
export class DiffMinimap {
  readonly frame: MinimapFrame<Data>
  readonly observer: ResizeObserver

  constructor(parent: HTMLElement, body: HTMLElement, source: () => DiffSource) {
    const frame = new MinimapFrame(new DiffSurface(body, source), parent)
    frame.root.classList.add("dv-minimap")
    this.frame = frame
    this.observer = new ResizeObserver(() => {
      frame.root.hidden = parent.clientWidth < MIN_EDITOR_WIDTH
      frame.schedule()
    })
    this.observer.observe(parent)
  }

  /** Repaints after the diff's text, rows or colors changed. */
  changed() {
    this.frame.invalidate()
    this.frame.schedule()
  }

  destroy() {
    this.observer.disconnect()
    this.frame.destroy()
  }
}

/** Tells `changed` whenever an editor's text, rows, syntax or decorations change. */
export const minimapFeed = (changed: () => void): Extension => EditorView.updateListener.of(update => {
  if (update.docChanged || update.heightChanged || update.geometryChanged || update.viewportChanged
    || update.transactions.some(transaction => transaction.effects.length > 0) || syntaxTree(update.state) !== syntaxTree(update.startState)) changed()
})
