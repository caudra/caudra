import { RangeSet, StateEffect, StateField, type Range, type Text } from "@codemirror/state"
import { Decoration, EditorView, GutterMarker, WidgetType, gutter, type DecorationSet } from "@codemirror/view"
import type { Tree } from "@lezer/common"
import { highlightTree, type Highlighter } from "@lezer/highlight"

import type { DiffModel, HunkRef, Lines, MoveLink, Side, SideLayout, UnifiedLayout } from "./model"

/** Block widgets that share a line stack in this order: the previous change's gap, the next
 * hunk's header, then that hunk's deleted lines. */
const GAP_SIDE = -3
const HEADER_SIDE = -2
const DELETED_SIDE = -1
/** Past the last line a widget sits below it, keeping the same order. */
const END_SIDE = 4

/** What the widgets of a diff call back into. */
export type Handlers = {
  expand(key: string): void
  reveal(target: MoveLink["target"]): void
  /** A header's action slot was added to or removed from the page. */
  slot(hunk: number, element: HTMLElement, mounted: boolean): void
}

type Painted = { decorations: DecorationSet; numbers: RangeSet<GutterMarker> }
export const setDiff = StateEffect.define<Painted>()

export const painted = StateField.define<Painted>({
  create: () => ({ decorations: Decoration.none, numbers: RangeSet.empty }),
  update(value, transaction) {
    for (const effect of transaction.effects) if (effect.is(setDiff)) return effect.value
    return transaction.docChanged ? { decorations: value.decorations.map(transaction.changes), numbers: value.numbers.map(transaction.changes) } : value
  },
  provide: field => EditorView.decorations.from(field, value => value.decorations),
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

class NumberMarker extends GutterMarker {
  readonly numbers: readonly number[]
  constructor(numbers: readonly number[]) { super(); this.numbers = numbers }
  eq(other: NumberMarker) { return other.numbers.join() === this.numbers.join() }
  toDOM() {
    const column = element("div", "dv-numbers")
    for (const number of this.numbers) column.append(element("div", "", String(number)))
    return column
  }
}

class GapWidget extends WidgetType {
  readonly rows: number
  constructor(rows: number) { super(); this.rows = rows }
  eq(other: GapWidget) { return other.rows === this.rows }
  toDOM() {
    const gap = element("div", "dv-gap")
    gap.style.setProperty("--dv-rows", String(this.rows))
    gap.setAttribute("aria-hidden", "true")
    return gap
  }
}

class FoldWidget extends WidgetType {
  readonly key: string
  readonly label: string
  readonly handlers: Handlers
  constructor(key: string, label: string, handlers: Handlers) { super(); this.key = key; this.label = label; this.handlers = handlers }
  eq(other: FoldWidget) { return other.key === this.key && other.label === this.label }
  toDOM() {
    const button = element("button", "dv-fold", this.label)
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

class HeaderWidget extends WidgetType {
  readonly hunk: HunkRef
  readonly actions: boolean
  readonly handlers: Handlers
  constructor(hunk: HunkRef, actions: boolean, handlers: Handlers) { super(); this.hunk = hunk; this.actions = actions; this.handlers = handlers }
  eq(other: HeaderWidget) {
    return other.actions === this.actions && JSON.stringify(other.hunk) === JSON.stringify(this.hunk)
  }
  toDOM() {
    const header = element("div", "dv-hunk")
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
type DeletedLine = { number: number; text: string; className: string; styles: Style[]; link?: MoveLink }

/** Old lines drawn above the new ones they gave way to, in the unified view. */
class DeletedWidget extends WidgetType {
  readonly lines: DeletedLine[]
  readonly key: string
  readonly handlers: Handlers
  constructor(lines: DeletedLine[], key: string, handlers: Handlers) { super(); this.lines = lines; this.key = key; this.handlers = handlers }
  eq(other: DeletedWidget) { return other.key === this.key }
  get numbers() { return new NumberMarker(this.lines.map(line => line.number)) }
  toDOM() {
    const block = element("div", "dv-deleted")
    for (const line of this.lines) {
      const row = element("div", `dv-deleted-line ${line.className}`)
      row.dataset.oldLine = String(line.number)
      const cuts = [...new Set([0, line.text.length, ...line.styles.flatMap(style => [style.from, style.to])])].sort((a, b) => a - b)
      for (let at = 0; at + 1 < cuts.length; at++) {
        const [from, to] = [cuts[at], cuts[at + 1]]
        const className = line.styles.filter(style => style.from <= from && style.to >= to).map(style => style.className).join(" ")
        row.append(className ? element("span", className, line.text.slice(from, to)) : document.createTextNode(line.text.slice(from, to)))
      }
      if (line.link) row.append(linkButton(line.link, this.handlers))
      block.append(row)
    }
    return block
  }
}

function blockBefore(doc: Text, line: number, widget: WidgetType, side: number): Range<Decoration> {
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
}

function sideRanges({ side, doc, model, layout, actions }: SideInput, handlers: Handlers): Range<Decoration>[] {
  const ranges: Range<Decoration>[] = []
  for (const [line, kind] of model.kinds[side]) if (line <= doc.lines) ranges.push(Decoration.line({ class: `dv-line-${kind}` }).range(doc.line(line).from))
  for (const mark of model.marks[side]) {
    if (mark.line > doc.lines) continue
    const { from, to } = within(doc, mark.line, mark.from, mark.to)
    if (to > from) ranges.push(Decoration.mark({ class: `dv-mark-${mark.kind}` }).range(from, to))
  }
  for (const link of model.links[side]) if (link.line <= doc.lines) ranges.push(Decoration.widget({ widget: new LinkWidget(link, handlers), side: 1 }).range(doc.line(link.line).to))
  for (const fold of layout.folds) {
    const widget = new FoldWidget(fold.key, fold.label, handlers)
    ranges.push(fold.start < fold.end && fold.start <= doc.lines
      ? Decoration.replace({ widget, block: true }).range(doc.line(fold.start).from, doc.line(Math.min(fold.end - 1, doc.lines)).to)
      : blockBefore(doc, fold.start, widget, DELETED_SIDE))
  }
  for (const gap of layout.gaps) ranges.push(blockBefore(doc, gap.before, new GapWidget(gap.rows), GAP_SIDE))
  for (const header of layout.headers) ranges.push(blockBefore(doc, header.before, new HeaderWidget(model.hunks[header.hunk], actions, handlers), HEADER_SIDE))
  return ranges
}

/** One side of the split view. */
export function paintSide(input: SideInput, handlers: Handlers) {
  return setDiff.of({ decorations: Decoration.set(sideRanges(input, handlers), true), numbers: RangeSet.empty })
}

/** The old text's lines and their syntax, for deleted lines drawn in the unified view. */
export type OldText = { doc: Text; tree: Tree | null; highlighter: Highlighter; version: number; fileLine: (line: number) => number }

function oldLines(old: OldText, model: DiffModel, lines: Lines) {
  const links = new Map(model.links.old.map(link => [link.line, link]))
  const marks = new Map<number, Style[]>()
  for (const mark of model.marks.old) marks.set(mark.line, [...marks.get(mark.line) ?? [], { from: mark.from, to: mark.to, className: `dv-mark-${mark.kind}` }])
  return Array.from({ length: Math.min(lines.end, old.doc.lines + 1) - lines.start }, (_, offset) => {
    const number = lines.start + offset
    const line = old.doc.line(number)
    const styles = [...marks.get(number) ?? []]
    if (old.tree) highlightTree(old.tree, old.highlighter, (from, to, className) => styles.push({ from: from - line.from, to: to - line.from, className }), line.from, line.to)
    return { number: old.fileLine(number), text: line.text, className: `dv-line-${model.kinds.old.get(number) ?? "removed"}`, styles, link: links.get(number) }
  })
}

/** The new text with the old lines between, in the unified view. */
export function paintUnified(doc: Text, model: DiffModel, layout: UnifiedLayout, old: OldText, actions: boolean, handlers: Handlers) {
  const ranges = sideRanges({ side: "new", doc, model, layout, actions }, handlers)
  for (const { before, old: lines } of layout.deleted) {
    ranges.push(blockBefore(doc, before, new DeletedWidget(oldLines(old, model, lines), `${lines.start}:${lines.end}:${old.version}`, handlers), DELETED_SIDE))
  }
  const numbers = [...layout.oldLines].filter(([line]) => line <= doc.lines).map(([line, number]) => new NumberMarker([old.fileLine(number)]).range(doc.line(line).from))
  return setDiff.of({ decorations: Decoration.set(ranges, true), numbers: RangeSet.of(numbers, true) })
}

/** The old line numbers beside the new ones in the unified view. */
export const oldNumbers = gutter({
  class: "dv-old-numbers",
  markers: view => view.state.field(painted).numbers,
  widgetMarker: (_view, widget) => widget instanceof DeletedWidget ? widget.numbers : null,
  lineMarkerChange: update => update.transactions.some(transaction => transaction.effects.some(effect => effect.is(setDiff))),
  initialSpacer: view => new NumberMarker([view.state.doc.lines]),
})
