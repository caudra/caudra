import { isolateHistory } from "@codemirror/commands"
import { defaultHighlightStyle, foldedRanges, language, unfoldEffect } from "@codemirror/language"
import { EditorState, RangeSet, StateEffect, StateField, type Text } from "@codemirror/state"
import { Decoration, EditorView, GutterMarker, WidgetType, gutter, keymap, type DecorationSet } from "@codemirror/view"

import { renderOldLines } from "#web/diff/editor"
import { HUNK_KEYS } from "#web/diff/hunk"
import { LazySyntax } from "#web/diff/lazy-syntax"
import { diffModel, type DiffModel, type DiffStructure, type HunkRef } from "#web/diff/model"
import { gutterButtons } from "./gutter-buttons"
import { minimapHighlight } from "./minimap-frame"
import "./change-gutter.css"

export type FileChanges = { structure: DiffStructure; old: string; stage?: (hunk: HunkRef) => void; stageDisabled?: string }
type Mark = { at: number; kind: "added" | "modified" | "deleted"; below: boolean }
export type ChangeHunk = { ref: HunkRef; from: number; to: number; insert: string; marks: Mark[] }
type Changes = { source: FileChanges | null; model: DiffModel | null; hunks: ChangeHunk[]; open: number | null; decorations: DecorationSet }

export const setChanges = StateEffect.define<FileChanges | null>()
const openChange = StateEffect.define<number | null>()
const lineStart = (doc: Text, line: number) => line > doc.lines ? doc.length : doc.line(Math.max(1, line)).from
const peekPosition = (doc: Text, hunk: ChangeHunk) => doc.lineAt(Math.max(hunk.from, hunk.to - 1)).to

export function changeHunks(state: EditorState, source: FileChanges, model = diffModel(source.structure, { old: source.old, new: state.sliceDoc() })): ChangeHunk[] {
  const old = EditorState.create({ doc: source.old, extensions: EditorState.lineSeparator.of(state.lineBreak) })
  const blocks = model.entries.flatMap(entry => entry.kind === "fold" ? entry.blocks : [entry]).filter(entry => entry.kind !== "same")
  return model.hunks.map(ref => ({
    ref, from: lineStart(state.doc, ref.new.start), to: lineStart(state.doc, ref.new.end),
    insert: old.sliceDoc(lineStart(old.doc, ref.old.start), lineStart(old.doc, ref.old.end)),
    marks: blocks.filter(block => block.new.start >= ref.new.start && block.old.start >= ref.old.start && block.old.end <= ref.old.end && block.new.end <= ref.new.end).flatMap<Mark>(block => {
      if (block.new.start === block.new.end) return [{ at: lineStart(state.doc, block.new.start), kind: "deleted" as const, below: block.new.start > state.doc.lines }]
      const kind = block.old.start === block.old.end ? "added" : "modified"
      return Array.from({ length: block.new.end - block.new.start }, (_, offset) => ({ at: lineStart(state.doc, block.new.start + offset), kind, below: false }))
    }),
  }))
}

export const changeState = StateField.define<Changes>({
  create: () => ({ source: null, model: null, hunks: [], open: null, decorations: Decoration.none }),
  update(value, transaction) {
    let { source, model, hunks, open } = value
    if (transaction.docChanged) hunks = hunks.map(hunk => ({
      ...hunk, from: transaction.changes.mapPos(hunk.from, -1), to: transaction.changes.mapPos(hunk.to, 1),
      marks: hunk.marks.map(mark => ({ ...mark, at: transaction.changes.mapPos(mark.at, 1) })),
    }))
    for (const effect of transaction.effects) {
      if (effect.is(setChanges)) {
        const next = effect.value
        if (next?.structure === source?.structure && next?.old === source?.old && next?.stage === source?.stage && next?.stageDisabled === source?.stageDisabled) continue
        if (next?.structure !== source?.structure || next?.old !== source?.old) {
          model = next ? diffModel(next.structure, { old: next.old, new: transaction.state.sliceDoc() }) : null
          hunks = next && model ? changeHunks(transaction.state, next, model) : []
          if (open !== null && !hunks[open]) open = null
        }
        source = next
      }
      if (effect.is(openChange)) open = effect.value
    }
    if (source === value.source && hunks === value.hunks && open === value.open) return value
    const hunk = open === null ? undefined : hunks[open]
    const decorations = hunk && source && model ? Decoration.set([Decoration.widget({
      widget: new ChangePeek(hunk, hunks.length, source, model), block: true, side: 1,
    }).range(peekPosition(transaction.newDoc, hunk))]) : Decoration.none
    return { source, model, hunks, open, decorations }
  },
  provide: field => EditorView.decorations.from(field, value => value.decorations),
})

function closePeek(view: EditorView) {
  if (view.state.field(changeState).open === null) return false
  view.dispatch({ effects: openChange.of(null) })
  view.focus()
  return true
}

function showPeek(view: EditorView, index: number, focus: boolean) {
  const hunk = view.state.field(changeState).hunks[index]
  if (!hunk) return false
  const peek = peekPosition(view.state.doc, hunk)
  const unfold: StateEffect<unknown>[] = []
  foldedRanges(view.state).between(hunk.from, hunk.to, (from, to) => {
    if ((from <= peek && peek < to) || hunk.marks.some(mark => from < mark.at && mark.at <= to)) unfold.push(unfoldEffect.of({ from, to }))
  })
  view.dispatch({ effects: [...unfold, openChange.of(index), EditorView.scrollIntoView(Math.max(hunk.from, hunk.to - 1), { y: "center" })] })
  if (focus) {
    const peek = view.dom.querySelector<HTMLElement>(".cm-change-peek")
    if (peek) peek.focus()
    else view.requestMeasure({ read: () => view.dom.querySelector<HTMLElement>(".cm-change-peek"), write: peek => peek?.focus() })
  }
  return true
}

function moveChange(view: EditorView, direction: number) {
  const { hunks, open } = view.state.field(changeState)
  if (!hunks.length) return false
  const cursor = view.state.selection.main.head
  let next = open !== null ? open + direction : direction > 0 ? hunks.findIndex(hunk => hunk.to >= cursor) : hunks.findLastIndex(hunk => hunk.from <= cursor)
  if (next < 0 && direction > 0) next = 0
  return showPeek(view, (next + hunks.length) % hunks.length, true)
}

export function revertChange(view: EditorView, index: number) {
  const hunk = view.state.field(changeState).hunks[index]
  if (!hunk || view.state.readOnly) return false
  view.dispatch({ changes: { from: hunk.from, to: hunk.to, insert: hunk.insert }, effects: openChange.of(null), annotations: isolateHistory.of("full"), userEvent: "input.revert" })
  view.focus()
  return true
}

function stageChange(view: EditorView, index: number) {
  const { source, hunks } = view.state.field(changeState)
  if (!source?.stage || source.stageDisabled || !hunks[index]) return false
  source.stage(hunks[index].ref)
  return true
}

function atCursor(view: EditorView, action: (view: EditorView, index: number) => boolean) {
  const cursor = view.state.selection.main.head
  const index = view.state.field(changeState).hunks.findIndex(hunk => cursor >= hunk.from && (cursor < hunk.to || cursor === hunk.to && (hunk.from === hunk.to || cursor === view.state.doc.length)))
  return index >= 0 && action(view, index)
}

class ChangeMarker extends GutterMarker {
  readonly index: number
  readonly mark: Mark
  constructor(index: number, mark: Mark) { super(); this.index = index; this.mark = mark }
  eq(other: ChangeMarker) { return this.index === other.index && this.mark.kind === other.mark.kind && this.mark.below === other.mark.below }
  toDOM(view: EditorView) {
    const button = document.createElement("button")
    button.type = "button"
    button.className = `cm-change-marker cm-change-${this.mark.kind}${this.mark.below ? " cm-change-below" : ""}`
    button.setAttribute("aria-label", `Show change ${this.index + 1}`)
    button.title = `Show change ${this.index + 1}`
    button.onclick = () => view.state.field(changeState).open === this.index ? closePeek(view) : showPeek(view, this.index, false)
    return button
  }
}

class ChangePeek extends WidgetType {
  readonly hunk: ChangeHunk
  readonly count: number
  readonly source: FileChanges
  readonly model: DiffModel
  constructor(hunk: ChangeHunk, count: number, source: FileChanges, model: DiffModel) {
    super(); this.hunk = hunk; this.count = count; this.source = source; this.model = model
  }
  eq(other: ChangePeek) { return this.hunk === other.hunk && this.count === other.count && this.source.stageDisabled === other.source.stageDisabled }
  updateDOM(dom: HTMLElement, view: EditorView) {
    const focused = dom.contains(document.activeElement) ? document.activeElement?.getAttribute("aria-label") : null
    const next = this.toDOM(view)
    dom.setAttribute("aria-label", next.getAttribute("aria-label")!)
    dom.replaceChildren(...next.childNodes)
    if (focused) queueMicrotask(() => {
      if (!view.dom.contains(dom)) return
      const target = [...dom.querySelectorAll("button")].find(button => button.getAttribute("aria-label") === focused && !button.disabled) ?? dom
      target.focus()
    })
    return true
  }
  toDOM(view: EditorView) {
    const group = document.createElement("div")
    group.className = "cm-change-peek"
    group.setAttribute("role", "group")
    const label = `Change ${this.hunk.ref.index + 1} of ${this.count}`
    group.setAttribute("aria-label", label)
    group.tabIndex = -1
    const toolbar = document.createElement("div")
    toolbar.className = "cm-change-toolbar"
    const counter = document.createElement("span")
    counter.textContent = label
    toolbar.append(counter)
    const button = (label: string, action: () => void, disabled?: string) => {
      const control = document.createElement("button")
      control.type = "button"
      control.textContent = label
      control.setAttribute("aria-label", label)
      control.disabled = !!disabled
      if (disabled) control.title = disabled
      control.onclick = action
      toolbar.append(control)
    }
    button("Previous change", () => { moveChange(view, -1) })
    button("Next change", () => { moveChange(view, 1) })
    button("Revert", () => { revertChange(view, this.hunk.ref.index) })
    button("Stage", () => { stageChange(view, this.hunk.ref.index) }, this.source.stageDisabled)
    button("Close", () => { closePeek(view) })
    group.append(toolbar)
    const old = EditorState.create({ doc: this.source.old, extensions: EditorState.lineSeparator.of(view.state.lineBreak) })
    const content = document.createElement("div")
    content.className = "cm-change-old"
    const parser = view.state.facet(language)?.parser
    renderOldLines(content, { doc: old.doc, syntax: parser ? new LazySyntax(parser, old.doc.toString()) : null,
      highlighter: view.state.facet(minimapHighlight) ?? defaultHighlightStyle, version: 0, fileLine: line => line }, this.model, this.hunk.ref.old)
    group.append(content)
    group.onkeydown = event => {
      if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); closePeek(view) }
      else if (event.altKey && event.key === "F3") { event.preventDefault(); event.stopPropagation(); moveChange(view, event.shiftKey ? -1 : 1) }
    }
    return group
  }
}

/** The start of the line that shows `position`: a folded line shows on its fold's first line. */
function shownLine(state: EditorState, position: number) {
  let start = state.doc.lineAt(position).from
  foldedRanges(state).between(start, start, (from, to) => {
    if (from >= start || start > to) return
    start = state.doc.lineAt(from).from
    return false
  })
  return start
}

/** One marker per shown line, the first of its marks, so a folded change marks its fold's first line. */
export function changeMarkers(state: EditorState) {
  const marked = new Set<number>()
  return RangeSet.of(state.field(changeState).hunks.flatMap((hunk, index) => hunk.marks.flatMap(mark => {
    const line = shownLine(state, mark.at)
    if (marked.has(line)) return []
    marked.add(line)
    return [new ChangeMarker(index, mark).range(line)]
  })), true)
}

export const changeGutter = [changeState, gutter({
  class: "cm-change-gutter",
  markers: view => changeMarkers(view.state),
}), gutterButtons, keymap.of([
  { key: "Alt-F3", run: view => moveChange(view, 1) },
  { key: "Alt-Shift-F3", run: view => moveChange(view, -1) },
  { key: HUNK_KEYS.stage, run: view => atCursor(view, stageChange) },
  { key: HUNK_KEYS.revert, run: view => atCursor(view, revertChange) },
  { key: "Escape", run: closePeek },
])]
