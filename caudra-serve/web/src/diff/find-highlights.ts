import { StateEffect, StateField, type Text } from "@codemirror/state"
import { Decoration, EditorView, ViewPlugin, type ViewUpdate } from "@codemirror/view"

import type { Match } from "#web/workbench/occurrences"
import type { FindMatch } from "./find"
import { fileLine, type Excerpt } from "./model"
import { rowRanges } from "./occurrences"

export const FIND_MATCH = "dv-find-match"
export const FIND_CURRENT = "dv-find-current"
export const DELETED_FIND = "dv-find"
export const DELETED_FIND_CURRENT = "dv-find-current"
const mark = Decoration.mark({ class: FIND_MATCH })
const currentMark = Decoration.mark({ class: `${FIND_MATCH} ${FIND_CURRENT}` })
const highlights = new Map<string, Highlight>()

type DeletedMatch = Match & { current: boolean }
type DeletedRows = ReadonlyMap<number, DeletedMatch[]>
type FindMarks = { matches: FindMatch[]; current?: FindMatch; deleted: DeletedRows }

export function deletedFindRows(doc: Text, matches: FindMatch[], current: FindMatch | undefined, excerpt?: Excerpt): DeletedRows {
  const rows = new Map<number, DeletedMatch[]>()
  for (const match of matches) {
    if (match.side !== "old") continue
    for (let number = match.line; number <= doc.lineAt(match.to).number; number++) {
      const line = doc.line(number)
      const from = Math.max(0, match.from - line.from)
      const to = Math.min(line.length, match.to - line.from)
      if (from >= to) continue
      const key = fileLine(excerpt, "old", number)
      const found = rows.get(key) ?? []
      found.push({ from, to, current: match === current })
      rows.set(key, found)
    }
  }
  return rows
}

export const setFindMarks = StateEffect.define<FindMarks>()
export const findMarks = StateField.define({
  create: () => ({ decorations: Decoration.none, deleted: new Map() as DeletedRows }),
  update(value, transaction) {
    for (const effect of transaction.effects) if (effect.is(setFindMarks)) {
      const { matches, current, deleted } = effect.value
      return { decorations: Decoration.set(matches.map(match => (match === current ? currentMark : mark).range(match.from, match.to)), true), deleted }
    }
    return transaction.docChanged ? { ...value, decorations: value.decorations.map(transaction.changes) } : value
  },
  provide: field => EditorView.decorations.from(field, value => value.decorations),
})

export const deletedFind = ViewPlugin.fromClass(class {
  readonly view: EditorView
  ranges = new Map<string, Range[]>()
  constructor(view: EditorView) { this.view = view }
  update(update: ViewUpdate) { if (update.startState.field(findMarks) !== update.state.field(findMarks)) this.paint() }
  docViewUpdate() { this.paint() }
  destroy() { this.replace(DELETED_FIND, []); this.replace(DELETED_FIND_CURRENT, []) }

  paint() {
    const matches = this.view.state.field(findMarks).deleted
    if (!matches.size) { this.destroy(); return }
    const all: Range[] = []
    const current: Range[] = []
    for (const row of this.view.dom.querySelectorAll<HTMLElement>(".dv-deleted-line")) {
      const found = matches.get(Number(row.dataset.oldLine)) ?? []
      all.push(...rowRanges(row, doc => found.filter(match => match.to <= doc.length))!)
      current.push(...rowRanges(row, doc => found.filter(match => match.current && match.to <= doc.length))!)
    }
    this.replace(DELETED_FIND, all)
    this.replace(DELETED_FIND_CURRENT, current)
  }

  replace(name: string, ranges: Range[]) {
    if (typeof Highlight === "undefined") return
    let highlight = highlights.get(name)
    for (const range of this.ranges.get(name) ?? []) highlight?.delete(range)
    this.ranges.set(name, ranges)
    if (ranges.length && !highlight) {
      highlight = new Highlight()
      highlight.priority = name === DELETED_FIND_CURRENT ? 2 : 1
      highlights.set(name, highlight)
      CSS.highlights.set(name, highlight)
    }
    for (const range of ranges) highlight!.add(range)
    if (highlight?.size === 0) { CSS.highlights.delete(name); highlights.delete(name) }
  }
})
