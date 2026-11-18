import { SearchQuery } from "@codemirror/search"
import { Text } from "@codemirror/state"

import { MAX_MATCHES, type Match } from "#web/workbench/occurrences"
import { splitAlignment, unifiedLayout, type DiffModel, type Side } from "./model"

const LINE_BREAK = /\r?\n/
const SIDES = ["new", "old"] as const

export type FindMatch = Match & { side: Side; line: number; fold?: string }
export type FindResult = { matches: FindMatch[]; invalid: boolean; capped: boolean }
export type DiffMode = "unified" | "split"

/** Positions and lines refer to the displayed documents, not the file numbers of an excerpt. */
export function findMatches(old: string, next: string, model: DiffModel, mode: DiffMode, query: SearchQuery): FindResult {
  if (!query.search || !query.valid) return { matches: [], invalid: !!query.search && !query.valid, capped: false }
  const folds = model.entries.filter(entry => entry.kind === "fold")
  const expanded = new Set(folds.map(fold => fold.key))
  const deleted = mode === "unified" ? unifiedLayout(model, expanded).deleted : []
  const anchors = mode === "split" ? splitAlignment(model, expanded).anchors : []
  const rows: Record<Side, Map<number, number>> = { old: new Map(), new: new Map() }
  let previous = { old: 1, new: 1 }
  let row = 1
  for (const anchor of anchors) {
    for (const side of SIDES) for (let line = previous[side]; line < anchor[side]; line++) rows[side].set(line, row + line - previous[side])
    row += Math.max(anchor.old - previous.old, anchor.new - previous.new)
    previous = anchor
  }
  const found: { match: FindMatch; row: number }[] = []
  for (const side of SIDES) {
    const doc = Text.of((side === "old" ? old : next).split(LINE_BREAK))
    const cursor = query.getCursor(doc)
    let count = 0
    for (let result = cursor.next(); !result.done; result = cursor.next()) {
      const { from, to } = result.value
      if (from === to) continue
      const line = doc.lineAt(from).number
      const block = side === "old" && mode === "unified" ? deleted.find(block => line >= block.old.start && line < block.old.end) : undefined
      if (side === "old" && mode === "unified" && !block) continue
      const fold = folds.find(fold => line >= fold[side].start && line < fold[side].end)?.key
      found.push({ match: { side, line, from, to, fold }, row: mode === "split" ? rows[side].get(line) ?? row : block?.before ?? line })
      if (++count > MAX_MATCHES) break
    }
  }
  const firstSide = mode === "unified" ? "old" : "new"
  found.sort((a, b) => a.row - b.row || (a.match.side === b.match.side ? a.match.from - b.match.from : a.match.side === firstSide ? -1 : 1))
  return { matches: found.slice(0, MAX_MATCHES).map(({ match }) => match), invalid: false, capped: found.length > MAX_MATCHES }
}
