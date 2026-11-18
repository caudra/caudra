import { Text } from "@codemirror/state"
import { ViewPlugin, type EditorView, type ViewUpdate } from "@codemirror/view"

import { MAX_MATCHES, findOccurrences, occurrence, occurrenceChanged, type Match } from "#web/workbench/occurrences"

/** The CSS highlight that marks matches in the old lines a unified diff draws as widgets. */
export const DELETED_OCCURRENCE = "dv-occurrence"
const DELETED_ROWS = ".dv-deleted-line"

type Piece = { node: Node; start: number; end: number }

/** Maps text matches to DOM ranges across syntax tokens, leaving move links out. */
export function rowRanges(row: HTMLElement, match: (text: Text) => Match[] | null): Range[] | null {
  const walker = document.createTreeWalker(row, NodeFilter.SHOW_TEXT, {
    acceptNode: node => node.parentElement?.closest("button") ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT,
  })
  const pieces: Piece[] = []
  let text = ""
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    pieces.push({ node, start: text.length, end: text.length + node.nodeValue!.length })
    text += node.nodeValue
  }
  const matches = match(Text.of([text]))
  return matches && matches.filter(({ from, to }) => from < to).map(({ from, to }) => {
    const start = pieces.find(piece => from < piece.end)!
    const end = pieces.find(piece => to <= piece.end)!
    const range = document.createRange()
    range.setStart(start.node, from - start.start)
    range.setEnd(end.node, to - end.start)
    return range
  })
}

let shared: Highlight | null = null

/** Highlights the occurrence in the old lines of a unified diff, which are not the editor's text. */
export const deletedOccurrences = ViewPlugin.fromClass(class {
  readonly view: EditorView
  ranges: Range[] = []
  constructor(view: EditorView) { this.view = view }
  update(update: ViewUpdate) { if (occurrenceChanged(update)) this.paint() }
  docViewUpdate() { this.paint() }
  destroy() { this.replace([]) }

  paint() {
    const query = this.view.state.field(occurrence)
    if (!query) return this.replace([])
    const categorize = this.view.state.charCategorizer(0)
    const ranges: Range[] = []
    for (const row of this.view.dom.querySelectorAll<HTMLElement>(DELETED_ROWS)) {
      const found = rowRanges(row, doc => findOccurrences(doc, query, 0, doc.length, categorize, MAX_MATCHES - ranges.length))
      if (!found) return this.replace([])
      ranges.push(...found)
    }
    this.replace(ranges)
  }

  replace(ranges: Range[]) {
    if (typeof Highlight === "undefined" || (this.ranges.length === 0 && ranges.length === 0)) return
    for (const range of this.ranges) shared?.delete(range)
    this.ranges = ranges
    if (ranges.length && !shared) CSS.highlights.set(DELETED_OCCURRENCE, shared = new Highlight())
    for (const range of ranges) shared!.add(range)
    if (shared?.size === 0) {
      CSS.highlights.delete(DELETED_OCCURRENCE)
      shared = null
    }
  }
})
