import { RangeSet, StateEffect, StateField, type Range, type Text } from "@codemirror/state"
import { Decoration, EditorView, GutterMarker, ViewPlugin, WidgetType, gutter, gutterLineClass, gutterWidgetClass, lineNumberWidgetMarker, type DecorationSet } from "@codemirror/view"
import { highlightTree, type Highlighter } from "@lezer/highlight"

import { wrapIndent, wrapIndentClass, wrappedRows } from "#web/workbench/word-wrap"
import type { LazySyntax } from "./lazy-syntax"
import type { DiffModel, HunkRef, LineKind, Lines, MoveLink, Side, SideLayout, UnifiedLayout } from "./model"
import { SEPARATOR_REM } from "./sizes"

/** Block widgets that share a line stack in this order: the previous change's gap, the next
 * hunk's header, then that hunk's deleted lines or opening gap. */
export const GAP_SIDE = -3
const HEADER_SIDE = -2
export const DELETED_SIDE = -1
/** Past the last line a widget sits below it, keeping the same order. */
const END_SIDE = 4
const ROOT_FONT_PX = 16
/** Text whose width, over its length, is one character's in the editor's font. */
const WIDTH_SAMPLE = "0123456789abcdefghijklmnopqrstuvwxyz"
export type LineWidgetSpec = { key: string; side: Side; line: number }

/** The heights a diff's widgets estimate, read from the editor's style rather than from
 * CodeMirror, which has not measured anything when a new editor is first painted. A fold is a
 * button, which touch layouts draw at least as tall as a touch target. `wrap` is set where lines
 * wrap. */
export type Metrics = { lineHeight: number; separator: number; fold: number; wrap: Wrapping | null }
/** How lines wrap: `columns` characters fit on a row inside a line's padding, and a move link
 * after a line's text is `linkColumns` characters wide. */
type Wrapping = { columns: number; tabSize: number; linkColumns(label: string): number }

const px = (value: string) => parseFloat(value) || 0
const fontOf = (style: CSSStyleDeclaration) => `${style.fontStyle} ${style.fontWeight} ${style.fontSize} ${style.fontFamily}`

/** The parts of a line that `wrapping` measures. */
function lineSample() {
  const content = element("div", "cm-content")
  const line = content.appendChild(element("div", "cm-line"))
  const link = content.appendChild(element("button", "dv-move-link", ""))
  return { content, line, link }
}

type LineSample = ReturnType<typeof lineSample>

/** Adds every probe it reads to the editor before reading any style, so the page restyles once. */
export function metrics(view: EditorView, wrap: boolean): Metrics {
  const probe = element("button", "dv-fold", "")
  const sample = wrap ? lineSample() : null
  view.dom.append(probe, ...sample ? [sample.content] : [])
  const style = getComputedStyle(view.contentDOM)
  const lineHeight = parseFloat(style.lineHeight) || view.defaultLineHeight
  const rem = parseFloat(getComputedStyle(document.documentElement).fontSize) || ROOT_FONT_PX
  const touchTarget = px(getComputedStyle(probe).minHeight)
  const wrapped = sample && wrapping(view, style, sample)
  probe.remove()
  sample?.content.remove()
  const separator = rem * SEPARATOR_REM
  return { lineHeight, separator, fold: Math.max(separator, touchTarget), wrap: wrapped }
}

function wrapping(view: EditorView, style: CSSStyleDeclaration, sample: LineSample): Wrapping {
  const context = document.createElement("canvas").getContext("2d")
  const width = (font: string, text: string) => {
    if (!context) return 0
    context.font = font
    return context.measureText(text).width
  }
  const charWidth = width(fontOf(style), WIDTH_SAMPLE) / WIDTH_SAMPLE.length || view.defaultCharacterWidth
  const line = getComputedStyle(sample.line)
  const linkStyle = getComputedStyle(sample.link)
  const padding = px(line.paddingLeft) + px(line.paddingRight)
  const linkChrome = sample.link.getBoundingClientRect().width + px(linkStyle.marginLeft) + px(linkStyle.marginRight)
  const linkFont = fontOf(linkStyle)
  return {
    columns: Math.max(1, Math.floor((view.contentDOM.clientWidth - padding) / charWidth)),
    tabSize: view.state.tabSize,
    linkColumns: label => Math.ceil((linkChrome + width(linkFont, label)) / charWidth),
  }
}

/** The rows `text` wraps to, with `link` after it. */
const lineRows = ({ columns, tabSize, linkColumns }: Wrapping, text: string, link?: MoveLink) =>
  wrappedRows(text, tabSize, columns, link ? linkColumns(link.label) : 0)

/** What the widgets of a diff call back into. */
export type Handlers = {
  expand(key: string): void
  reveal(target: MoveLink["target"]): void
  /** A header's action slot was added to or removed from the page. */
  slot(hunk: number, element: HTMLElement, mounted: boolean): void
  lineSlot?(key: string): HTMLElement
  lineGap?(key: string): HTMLElement
  /** The height a line widget last had on the page, or -1 before it had one. */
  widgetHeight?(key: string): number
  lineAction?(side: Side, line: number, extend: boolean): void
}

/** Gutter cells beside a line, widget or deleted line, classed by what sits there. */
class CellClass extends GutterMarker {
  readonly elementClass: string
  constructor(elementClass: string) { super(); this.elementClass = elementClass }
  eq(other: CellClass) { return other.elementClass === this.elementClass }
}

const cellClass = (kind: LineKind | "gap" | "separator") => `dv-gutter-${kind}`
const CELLS = new Map((["removed", "added", "reindented", "moved"] as const).map(kind => [kind, new CellClass(cellClass(kind))]))
const GAP_CELL = new CellClass(cellClass("gap"))
const SEPARATOR_CELL = new CellClass(cellClass("separator"))

type Painted = { decorations: DecorationSet; cells: RangeSet<GutterMarker>; numbers: RangeSet<GutterMarker> }
export const setDiff = StateEffect.define<Painted>()

/** The diff painted over one editor. Its marks are outer decorations, so syntax tokens nest
 * inside them and a changed span stays one element. */
export const painted = StateField.define<Painted>({
  create: () => ({ decorations: Decoration.none, cells: RangeSet.empty, numbers: RangeSet.empty }),
  update(value, transaction) {
    for (const effect of transaction.effects) if (effect.is(setDiff)) return effect.value
    const { changes } = transaction
    return transaction.docChanged ? { decorations: value.decorations.map(changes), cells: value.cells.map(changes), numbers: value.numbers.map(changes) } : value
  },
  provide: field => [
    EditorView.outerDecorations.from(field, value => value.decorations),
    gutterLineClass.from(field, value => value.cells),
    gutterWidgetClass.of((_view, widget) => widget instanceof GapWidget ? GAP_CELL : isSeparator(widget) ? SEPARATOR_CELL : null),
    lineNumberWidgetMarker.of((_view, widget) => widget instanceof DeletedWidget ? widget.cells : null),
  ],
})

function element(tag: string, className: string, text?: string) {
  const node = document.createElement(tag)
  node.className = className
  if (text !== undefined) node.textContent = text
  return node
}

function linkButton(link: MoveLink, handlers: Handlers) {
  const button = element("button", "dv-move-link", link.label)
  button.setAttribute("type", "button")
  button.addEventListener("click", () => handlers.reveal(link.target))
  return button
}

/** `row` names the deleted line the row stands beside, whose height it takes. */
type NumberRow = { text: string; className: string; row?: string; widgets?: string[]; action?: number }

class NumberMarker extends GutterMarker {
  readonly rows: readonly NumberRow[]
  readonly handlers?: Handlers
  constructor(rows: readonly NumberRow[], handlers?: Handlers) { super(); this.rows = rows; this.handlers = handlers }
  eq(other: NumberMarker) { return JSON.stringify(other.rows) === JSON.stringify(this.rows) }
  toDOM() {
    const column = element("div", "dv-numbers")
    for (const { text, className, row, widgets, action } of this.rows) {
      const cell = column.appendChild(element("div", className, text))
      if (row) cell.dataset.row = row
      if (action !== undefined && this.handlers) cell.append(commentButton("old", action, this.handlers))
      for (const key of widgets ?? []) if (this.handlers?.lineGap) column.append(this.handlers.lineGap(key))
    }
    return column
  }
}

const numberMarker = (number: number) => new NumberMarker([{ text: String(number), className: "" }])

class GapWidget extends WidgetType {
  readonly rows: number
  readonly lineHeight: number
  constructor(rows: number, lineHeight: number) { super(); this.rows = rows; this.lineHeight = lineHeight }
  eq(other: GapWidget) { return other.rows === this.rows && other.lineHeight === this.lineHeight }
  get estimatedHeight() { return this.rows * this.lineHeight }
  toDOM() {
    const gap = element("div", "dv-gap")
    gap.style.setProperty("--dv-rows", String(this.rows))
    gap.setAttribute("aria-hidden", "true")
    return gap
  }
}

/** A gap as tall as the rows the other side wraps onto beyond this one's. */
export class SpacerWidget extends GapWidget {
  readonly height: number
  constructor(height: number) { super(0, 0); this.height = height }
  eq(other: GapWidget) { return other instanceof SpacerWidget && other.height === this.height }
  toDOM() {
    const gap = super.toDOM()
    this.updateDOM(gap)
    return gap
  }
  updateDOM(dom: HTMLElement) {
    dom.style.height = `${this.height}px`
    return true
  }
  get estimatedHeight() { return this.height }
}

/** Draws nothing, at the start of a line that may wrap, and estimates the rows the line wraps to.
 * CodeMirror gives a line it has not drawn a height of its own only when the line holds a
 * widget, the larger of the widget's and its own guess from the line's length; otherwise it
 * spreads one guess evenly over a run of lines, which a mix of long and short lines throws off
 * by rows, as does wrapping at words. A thumb drag then jumps by the difference as the lines
 * draw, since it places the scroller where its own move says and so undoes any correction. */
class WrapHint extends WidgetType {
  readonly height: number
  constructor(height: number) { super(); this.height = height }
  eq(other: WrapHint) { return other.height === this.height }
  get estimatedHeight() { return this.height }
  toDOM() { return element("span", "") }
}

/** A widget as tall as a hunk header, set on its element so the estimate CodeMirror gets is
 * the height it draws. */
abstract class SeparatorWidget extends WidgetType {
  readonly height: number
  constructor(height: number) { super(); this.height = height }
  get estimatedHeight() { return this.height }
  protected sized(node: HTMLElement) {
    node.style.height = `${this.height}px`
    return node
  }
}

class FoldWidget extends SeparatorWidget {
  readonly key: string
  readonly label: string
  readonly handlers: Handlers
  constructor(key: string, label: string, handlers: Handlers, height: number) { super(height); this.key = key; this.label = label; this.handlers = handlers }
  eq(other: FoldWidget) { return other.key === this.key && other.label === this.label && other.height === this.height }
  toDOM() {
    const button = this.sized(element("button", "dv-fold", this.label))
    button.setAttribute("type", "button")
    button.dataset.fold = this.key
    button.addEventListener("click", () => this.handlers.expand(this.key))
    return button
  }
}

class LinkWidget extends WidgetType {
  readonly link: MoveLink
  readonly handlers: Handlers
  constructor(link: MoveLink, handlers: Handlers) { super(); this.link = link; this.handlers = handlers }
  eq(other: LinkWidget) { return other.link.label === this.link.label }
  toDOM() { return linkButton(this.link, this.handlers) }
}

class HeaderWidget extends SeparatorWidget {
  readonly hunk: HunkRef
  readonly actions: boolean
  readonly handlers: Handlers
  constructor(hunk: HunkRef, actions: boolean, handlers: Handlers, height: number) { super(height); this.hunk = hunk; this.actions = actions; this.handlers = handlers }
  eq(other: HeaderWidget) {
    return other.actions === this.actions && other.height === this.height && JSON.stringify(other.hunk) === JSON.stringify(this.hunk)
  }
  toDOM() {
    const header = this.sized(element("div", "dv-hunk"))
    header.dataset.hunk = String(this.hunk.index)
    header.append(element("span", "dv-hunk-kind", this.hunk.kind))
    if (this.hunk.scope) header.append(element("span", "dv-hunk-scope", this.hunk.scope))
    if (this.actions) {
      const slot = element("span", "dv-hunk-actions")
      header.append(slot)
      this.handlers.slot(this.hunk.index, slot, true)
    }
    return header
  }
  destroy(dom: HTMLElement) {
    const slot = dom.querySelector<HTMLElement>(".dv-hunk-actions")
    if (slot) this.handlers.slot(this.hunk.index, slot, false)
  }
}

type Style = { from: number; to: number; className: string }
/** `tokens` reads the line's syntax when it is drawn, so a diff parses its old text only as far as the deleted lines in view. */
type DeletedLine = { number: number; text: string; kind: LineKind; marks: Style[]; tokens: () => Style[]; link?: MoveLink }

/** `text` from `from` to `to` into `parent`, its syntax tokens as spans. */
function fill(parent: HTMLElement, text: string, from: number, to: number, tokens: readonly Style[]) {
  let at = from
  for (const token of tokens) {
    const start = Math.max(token.from, at)
    const end = Math.min(token.to, to)
    if (end <= start) continue
    if (start > at) parent.append(text.slice(at, start))
    parent.append(element("span", token.className, text.slice(start, end)))
    at = end
  }
  if (to > at) parent.append(text.slice(at, to))
}

/** A hunk's header or a fold, which split the diff's runs of lines. */
export const isSeparator = (widget: WidgetType | null) => widget instanceof SeparatorWidget

/** Old lines drawn above the new ones they gave way to, in the unified view. */
class DeletedWidget extends WidgetType {
  readonly lines: DeletedLine[]
  /** The lines of the old text it draws. */
  readonly old: Lines
  readonly key: string
  readonly handlers: Handlers
  readonly widgets: LineWidgetSpec[]
  readonly actions: boolean
  /** How tall its lines draw, without the line widgets between them. */
  readonly linesHeight: number
  readonly wrap: Wrapping | null
  constructor(lines: DeletedLine[], start: number, key: string, handlers: Handlers, widgets: LineWidgetSpec[], actions: boolean, { lineHeight, wrap }: Metrics) {
    super()
    this.lines = lines
    this.wrap = wrap
    this.old = { start, end: start + lines.length }
    this.key = key
    this.handlers = handlers
    this.widgets = widgets
    this.actions = actions
    this.linesHeight = lineHeight * (wrap ? lines.reduce((sum, { text, link }) => sum + lineRows(wrap, text, link), 0) : lines.length)
  }
  eq(other: DeletedWidget) { return other.key === this.key }
  get estimatedHeight() { return this.widgets.reduce((height, { key }) => height + Math.max(0, this.handlers.widgetHeight?.(key) ?? 0), this.linesHeight) }
  private rows(numbers: boolean, actions = false) { return this.lines.map((line, index) => ({ text: numbers ? String(line.number) : "", className: cellClass(line.kind), row: this.row(index), widgets: this.widgets.filter(widget => widget.line === line.number).map(widget => widget.key), action: actions ? line.number : undefined })) }
  get numbers() { return new NumberMarker(this.rows(true), this.handlers) }
  get cells() { return new NumberMarker(this.rows(false), this.handlers) }
  get buttons() { return new NumberMarker(this.rows(false, this.actions), this.handlers) }
  row(index: number) { return `${this.key}:${index}` }
  ignoreEvent(event: Event) { return !(this.actions && event.type === "mousemove") }
  toDOM() {
    const block = element("div", "dv-deleted")
    const { wrap } = this
    this.lines.forEach(({ number, text, kind, marks, tokens: syntax, link }, index) => {
      const tokens = syntax()
      const hang = wrap ? wrapIndentClass(wrapIndent(text, wrap.tabSize, wrap.columns)) : ""
      const row = element("div", `dv-deleted-line dv-line-${kind} ${hang}`.trimEnd())
      row.dataset.oldLine = String(number)
      row.dataset.row = this.row(index)
      let at = 0
      for (const mark of marks) {
        fill(row, text, at, mark.from, tokens)
        const span = element("span", mark.className)
        fill(span, text, mark.from, mark.to, tokens)
        row.append(span)
        at = mark.to
      }
      fill(row, text, at, text.length, tokens)
      if (link) row.append(linkButton(link, this.handlers))
      block.append(row)
      for (const widget of this.widgets) if (widget.line === number && this.handlers.lineSlot) block.append(this.handlers.lineSlot(widget.key))
    })
    return block
  }
}

/** The old lines a unified view's block widget draws, if it draws any. */
export const deletedLines = (widget: WidgetType | null): Lines | null => widget instanceof DeletedWidget ? widget.old : null

class LineWidget extends WidgetType {
  readonly key: string
  readonly handlers: Handlers
  constructor(key: string, handlers: Handlers) { super(); this.key = key; this.handlers = handlers }
  eq(other: LineWidget) { return other.key === this.key }
  get estimatedHeight() { return this.handlers.widgetHeight?.(this.key) ?? -1 }
  toDOM() { return this.handlers.lineSlot!(this.key) }
}

function commentButton(side: Side, line: number, handlers: Handlers) {
  const button = element("button", "dv-line-action", "+")
  button.setAttribute("type", "button")
  button.setAttribute("aria-label", `Comment on line ${line} (${side} side)`)
  button.dataset.commentLine = String(line)
  button.dataset.commentSide = side
  button.addEventListener("click", event => { event.preventDefault(); handlers.lineAction?.(side, line, event.shiftKey) })
  return button
}

class CommentMarker extends GutterMarker {
  readonly side: Side
  readonly line: number
  readonly handlers: Handlers
  constructor(side: Side, line: number, handlers: Handlers) { super(); this.side = side; this.line = line; this.handlers = handlers }
  eq(other: CommentMarker) { return other.side === this.side && other.line === this.line }
  toDOM() { return commentButton(this.side, this.line, this.handlers) }
}

export function lineActions(side: Side, number: (line: number) => number, count: () => number, handlers: Handlers) {
  return [gutter({
    class: "dv-comment-gutter",
    lineMarker: (view, line) => {
      const local = view.state.doc.lineAt(line.from).number
      return local <= count() ? new CommentMarker(side, number(local), handlers) : null
    },
    widgetMarker: (_view, widget) => widget instanceof DeletedWidget ? widget.buttons : null,
    lineMarkerChange: update => update.docChanged || update.transactions.some(transaction => transaction.effects.some(effect => effect.is(setDiff))),
  }), EditorView.updateListener.of(update => {
    update.view.dom.querySelector(".cm-gutters")?.removeAttribute("aria-hidden")
  }), EditorView.domEventHandlers({
    mousemove(event, view) {
      const target = event.target instanceof Element ? event.target : null
      if (target?.closest(".cm-gutters")) return false
      const row = target?.closest<HTMLElement>(".cm-line, [data-old-line]")
      const old = row?.dataset.oldLine
      const line = old ? Number(old) : row ? number(view.state.doc.lineAt(view.posAtDOM(row)).number) : null
      for (const button of view.dom.querySelectorAll<HTMLElement>(".dv-line-action")) button.classList.toggle("dv-line-hover", button.dataset.commentSide === (old ? "old" : side) && Number(button.dataset.commentLine) === line)
      return false
    },
    mouseleave(_event, view) { for (const button of view.dom.querySelectorAll(".dv-line-hover")) button.classList.remove("dv-line-hover"); return false },
  })]
}

export function blockBefore(doc: Text, line: number, widget: WidgetType, side: number): Range<Decoration> {
  return line <= doc.lines
    ? Decoration.widget({ widget, block: true, side }).range(doc.line(line).from)
    : Decoration.widget({ widget, block: true, side: END_SIDE + side }).range(doc.length)
}

/** Clamps a span to its line, which an edit not yet re-diffed may have shortened. */
function within(doc: Text, line: number, from: number, to: number) {
  const { from: start, length } = doc.line(line)
  return { from: start + Math.min(from, length), to: start + Math.min(to, length) }
}

export type SideInput = {
  side: Side
  doc: Text
  model: DiffModel
  layout: SideLayout
  /** Whether headers on this side offer an action slot. */
  actions: boolean
  /** The heights of the widgets CodeMirror has not drawn yet. */
  metrics: Metrics
  widgets?: LineWidgetSpec[]
}

function sideRanges({ side, doc, model, layout, actions, metrics, widgets = [] }: SideInput, handlers: Handlers) {
  const ranges: Range<Decoration>[] = []
  const cells: Range<GutterMarker>[] = []
  for (const [line, kind] of model.kinds[side]) {
    if (line > doc.lines) continue
    const { from } = doc.line(line)
    ranges.push(Decoration.line({ class: `dv-line-${kind}` }).range(from))
    cells.push(CELLS.get(kind)!.range(from))
  }
  for (const mark of model.marks[side]) {
    if (mark.line > doc.lines) continue
    const { from, to } = within(doc, mark.line, mark.from, mark.to)
    if (to > from) ranges.push(Decoration.mark({ class: `dv-mark-${mark.kind}` }).range(from, to))
  }
  for (const link of model.links[side]) if (link.line <= doc.lines) ranges.push(Decoration.widget({ widget: new LinkWidget(link, handlers), side: 1 }).range(doc.line(link.line).to))
  for (const fold of layout.folds) {
    const widget = new FoldWidget(fold.key, fold.label, handlers, metrics.fold)
    ranges.push(fold.start < fold.end && fold.start <= doc.lines
      ? Decoration.replace({ widget, block: true }).range(doc.line(fold.start).from, doc.line(Math.min(fold.end - 1, doc.lines)).to)
      : blockBefore(doc, fold.start, widget, DELETED_SIDE))
  }
  for (const gap of layout.gaps) ranges.push(blockBefore(doc, gap.before, new GapWidget(gap.rows, metrics.lineHeight), gap.opening ? DELETED_SIDE : GAP_SIDE))
  for (const header of layout.headers) ranges.push(blockBefore(doc, header.before, new HeaderWidget(model.hunks[header.hunk], actions, handlers, metrics.separator), HEADER_SIDE))
  for (const widget of widgets) if (widget.line >= 1 && widget.line <= doc.lines) ranges.push(Decoration.widget({ widget: new LineWidget(widget.key, handlers), block: true, side: 1 }).range(doc.line(widget.line).to))
  const { wrap } = metrics
  if (wrap) {
    const links = new Map(model.links[side].map(link => [link.line, link]))
    for (let number = 1; number <= doc.lines; number++) {
      const { from, text } = doc.line(number)
      const link = links.get(number)
      if (text.length + (link ? wrap.linkColumns(link.label) : 0) > wrap.columns / 2) ranges.push(Decoration.widget({ widget: new WrapHint(metrics.lineHeight * lineRows(wrap, text, link)), side: -1 }).range(from))
    }
  }
  return { ranges, cells: RangeSet.of(cells, true) }
}

/** One side of the split view. */
export function paintSide(input: SideInput, handlers: Handlers) {
  const { ranges, cells } = sideRanges(input, handlers)
  return setDiff.of({ decorations: Decoration.set(ranges, true), cells, numbers: RangeSet.empty })
}

/** The old text's lines and their syntax, for deleted lines drawn in the unified view. */
export type OldText = { doc: Text; syntax: LazySyntax | null; highlighter: Highlighter; version: number; fileLine: (line: number) => number }

/** The old side's move links and marks by line, which each deleted block reads its own from. */
type OldMarks = { links: Map<number, MoveLink>; marks: Map<number, Style[]> }

function oldMarks(model: DiffModel): OldMarks {
  const links = new Map(model.links.old.map(link => [link.line, link]))
  const marks = new Map<number, Style[]>()
  for (const mark of model.marks.old) {
    const style = { from: mark.from, to: mark.to, className: `dv-mark-${mark.kind}` }
    const line = marks.get(mark.line)
    if (line) line.push(style)
    else marks.set(mark.line, [style])
  }
  return { links, marks }
}

function oldLines(old: OldText, model: DiffModel, lines: Lines, { links, marks }: OldMarks): DeletedLine[] {
  return Array.from({ length: Math.min(lines.end, old.doc.lines + 1) - lines.start }, (_, offset) => {
    const number = lines.start + offset
    const line = old.doc.line(number)
    const tokens = () => {
      const found: Style[] = []
      if (old.syntax) highlightTree(old.syntax.upTo(line.to), old.highlighter, (from, to, className) => found.push({ from: from - line.from, to: to - line.from, className }), line.from, line.to)
      return found
    }
    return { number: old.fileLine(number), text: line.text, kind: model.kinds.old.get(number) ?? "removed", marks: marks.get(number) ?? [], tokens, link: links.get(number) }
  })
}

export function renderOldLines(parent: HTMLElement, old: OldText, model: DiffModel, lines: Lines) {
  for (const line of oldLines(old, model, lines, oldMarks(model))) {
    const row = element("div", "cm-change-old-line")
    fill(row, line.text, 0, line.text.length, line.tokens())
    parent.append(row)
  }
}

/** The new text with the old lines between, in the unified view. */
export function paintUnified(doc: Text, model: DiffModel, layout: UnifiedLayout, old: OldText, actions: boolean, handlers: Handlers, metrics: Metrics, widgets: LineWidgetSpec[] = [], lineActions = false) {
  const paired = new Map([...layout.oldLines].map(([next, before]) => [before, next]))
  const mapped = widgets.flatMap(widget => widget.side === "new" ? [widget] : paired.has(widget.line) ? [{ ...widget, line: paired.get(widget.line)! }] : [])
  const { ranges, cells } = sideRanges({ side: "new", doc, model, layout, actions, metrics, widgets: mapped }, handlers)
  const marks = oldMarks(model)
  for (const { before, old: lines } of layout.deleted) {
    const own = widgets.filter(widget => widget.side === "old" && widget.line >= lines.start && widget.line < lines.end).map(widget => ({ ...widget, line: old.fileLine(widget.line) }))
    ranges.push(blockBefore(doc, before, new DeletedWidget(oldLines(old, model, lines, marks), lines.start, `${lines.start}:${lines.end}:${old.version}`, handlers, own, lineActions, metrics), DELETED_SIDE))
  }
  const numbers = [...layout.oldLines].filter(([line]) => line <= doc.lines).map(([line, number]) => numberMarker(old.fileLine(number)).range(doc.line(line).from))
  return setDiff.of({ decorations: Decoration.set(ranges, true), cells, numbers: RangeSet.of(numbers, true) })
}

/** Gives each gutter row beside a deleted line the height that line wraps to. */
const rowHeights = {
  key: "dv-row-heights",
  read: (view: EditorView): [string, number][] => [...view.contentDOM.querySelectorAll<HTMLElement>(".dv-deleted-line[data-row]")].map(row => [row.dataset.row!, row.getBoundingClientRect().height]),
  write: (heights: [string, number][], view: EditorView) => {
    const byRow = new Map(heights)
    for (const cell of view.dom.querySelectorAll<HTMLElement>(".cm-gutters [data-row]")) {
      const height = byRow.get(cell.dataset.row!)
      cell.style.height = height ? `${height}px` : ""
    }
  },
}

const deletedRowHeights = ViewPlugin.define(view => {
  view.requestMeasure(rowHeights)
  return { update: update => update.view.requestMeasure(rowHeights) }
})

/** The old line numbers beside the new ones in the unified view. */
export const oldNumbers = [deletedRowHeights, gutter({
  class: "dv-old-numbers",
  markers: view => view.state.field(painted).numbers,
  widgetMarker: (_view, widget) => widget instanceof DeletedWidget ? widget.numbers : null,
  lineMarkerChange: update => update.transactions.some(transaction => transaction.effects.some(effect => effect.is(setDiff))),
  initialSpacer: view => numberMarker(view.state.doc.lines),
})]
