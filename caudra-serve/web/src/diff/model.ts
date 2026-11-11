import { Chunk } from "@codemirror/merge"
import { Text } from "@codemirror/state"

import type { FileDiff } from "@/workbench/schema"

/** Lines of context a browser-built structure keeps around each change, as the server does. */
const CONTEXT_LINES = 3
/** The shortest run of unchanged lines outside every hunk that folds behind an expander. */
const MIN_UNCHANGED_FOLD = 4
const SCAN_LIMIT = 500
const LINE_BREAK = /\r?\n/
const FINAL_BREAK = /\r?\n$/
const LINE_ENGINE = "line:"
const CLIENT_ENGINE = "line:client"
/** Why the server compared line by line when a syntax-aware diff was in reach. A line engine
 * for a file with no grammar needs no note. */
const LINE_REASONS: Record<string, string> = {
  file_too_large: "the file is too large",
  line_too_long: "a line is too long",
  minified: "the file looks minified",
  tree_nodes: "the change is too large",
  match_nodes: "the change is too large",
  work_limit: "the change is too large",
  parse_deadline: "parsing took too long",
  diff_deadline: "the comparison took too long",
  error_ratio: "the file did not parse cleanly",
  parser: "the file did not parse",
}

export type DiffStructure = NonNullable<FileDiff["structure"]>
/** Where each run of an excerpt's lines sits in its file: `[line, fileLine]` per side. */
export type Excerpt = Record<"old" | "new", [number, number][]>
type WireHunk = DiffStructure["hunks"][number]
type WireRow = WireHunk["rows"][number]
type WireSpan = Extract<WireRow, { 0: "-" | "+" }>[2][number]

export type Side = "old" | "new"
export type LineKind = "removed" | "added" | "reindented" | "moved"
export type MarkKind = "changed" | "whitespace" | "moved"
/** 1-based line numbers `[start, end)` of one side. */
export type Lines = { start: number; end: number }
export type Mark = { line: number; from: number; to: number; kind: MarkKind }
export type MoveLink = { line: number; label: string; target: { side: Side; line: number } }
/** A hunk as a header and its actions see it. */
export type HunkRef = { index: number; kind: WireHunk["kind"]; scope?: string; old: Lines; new: Lines }
type Block = { kind: "same" | "reindent" | "change"; old: Lines; new: Lines }
type Fold = { kind: "fold"; key: string; label: string; old: Lines; new: Lines; blocks: Block[] }
export type Entry = Block | Fold

/** One file's diff in rows the view draws: entries cover both texts top to bottom. */
export type DiffModel = {
  entries: Entry[]
  kinds: Record<Side, ReadonlyMap<number, LineKind>>
  marks: Record<Side, Mark[]>
  links: Record<Side, MoveLink[]>
  hunks: HunkRef[]
  /** Where each run of changed rows starts, for previous and next change. */
  changes: { old: number; new: number }[]
}

/** Lines of one side: a widget `before` a line sits above it, or below the last line past the end. */
export type SideLayout = {
  gaps: { before: number; rows: number }[]
  folds: { key: string; label: string; start: number; end: number }[]
  headers: { before: number; hunk: number }[]
}
export type UnifiedLayout = SideLayout & {
  deleted: { before: number; old: Lines }[]
  /** The old line each paired new line continues. */
  oldLines: ReadonlyMap<number, number>
}

/** `text` without the line break that ends its last line, which starts no line of its own. */
export const withoutFinalBreak = (text: string) => text.replace(FINAL_BREAK, "")

/** How many lines `text` has, counted the way the server counts them. */
export function lineCount(text: string): number {
  return text === "" ? 0 : withoutFinalBreak(text).split(LINE_BREAK).length
}

export function engineNote(engine: string): string | null {
  if (!engine.startsWith(LINE_ENGINE)) return null
  const reason = LINE_REASONS[engine.slice(LINE_ENGINE.length)]
  return reason ? `Compared line by line: ${reason}.` : null
}

/** The file line that line `line` of `side` stands for: itself, unless the texts are an excerpt. */
export function fileLine(excerpt: Excerpt | undefined, side: Side, line: number): number {
  const run = excerpt?.[side].findLast(([start]) => start <= line)
  return run ? run[1] + line - run[0] : line
}

const plural = (count: number, noun: string) => `${count} ${noun}${count === 1 ? "" : "s"}`
const extent = (start: number): Lines => ({ start, end: start })

export function diffModel(structure: DiffStructure, counts: Record<Side, number>, excerpt?: Excerpt): DiffModel {
  const kinds = { old: new Map<number, LineKind>(), new: new Map<number, LineKind>() }
  const marks: DiffModel["marks"] = { old: [], new: [] }
  const entries: Entry[] = []
  const hunks: HunkRef[] = []
  const changes: DiffModel["changes"] = []
  const moved = (side: Side, line: number) => structure.moves.some(move => {
    const [start, end] = side === "old" ? move.before : move.after
    return line >= start && line < end
  })
  const paint = (side: Side, line: number, spans: WireSpan[]) => {
    for (const [from, to, kind] of spans) marks[side].push({ line, from, to, kind: kind === "c" ? "changed" : kind === "w" ? "whitespace" : "moved" })
  }
  let old = 1
  let next = 1
  const unchanged = (count: number) => {
    if (count <= 0) return
    const block: Block = { kind: "same", old: { start: old, end: old + count }, new: { start: next, end: next + count } }
    entries.push(count >= MIN_UNCHANGED_FOLD ? { kind: "fold", key: `same:${old}`, label: plural(count, "unchanged line"), old: block.old, new: block.new, blocks: [block] } : block)
    old += count
    next += count
  }
  const take = (blocks: Entry[], floor: number, row: WireRow) => {
    const kind = row[0] === "=" ? "same" : row[0] === "~" ? "reindent" : "change"
    let block = blocks.length > floor ? blocks.at(-1) : undefined
    if (block?.kind !== kind) {
      block = { kind, old: extent(old), new: extent(next) }
      blocks.push(block)
    }
    if (row[0] !== "+") { old = row[1] + 1; block.old.end = old }
    if (row[0] === "=" || row[0] === "~") { next = row[2] + 1; block.new.end = next }
    if (row[0] === "+") { next = row[1] + 1; block.new.end = next }
    if (row[0] === "~") {
      kinds.old.set(row[1], "reindented")
      kinds.new.set(row[2], "reindented")
      paint("old", row[1], row[3])
      paint("new", row[2], row[4])
    }
    if (row[0] === "-" || row[0] === "+") {
      const side = row[0] === "-" ? "old" : "new"
      kinds[side].set(row[1], moved(side, row[1]) ? "moved" : side === "old" ? "removed" : "added")
      paint(side, row[1], row[2])
    }
  }
  structure.hunks.forEach((hunk, index) => {
    const start = { old: Math.max(1, hunk.before_start), new: Math.max(1, hunk.after_start) }
    unchanged(Math.min(start.old - old, start.new - next))
    old = start.old
    next = start.new
    const first = entries.length
    const folds = new Map(hunk.folds.map(([from, to]) => [from, to]))
    for (let row = 0; row < hunk.rows.length;) {
      const end = folds.get(row)
      if (end === undefined) {
        take(entries, first, hunk.rows[row++])
        continue
      }
      const fold: Fold = { kind: "fold", key: `fold:${old}:${next}`, label: `${plural(end - row, "line")} reformatted`, old: extent(old), new: extent(next), blocks: [] }
      while (row < end) take(fold.blocks, 0, hunk.rows[row++])
      fold.old.end = old
      fold.new.end = next
      entries.push(fold)
    }
    entries.slice(first).forEach((entry, at, own) => {
      if (entry.kind !== "same" && (at === 0 || own[at - 1].kind === "same")) changes.push({ old: entry.old.start, new: entry.new.start })
    })
    hunks.push({ index, kind: hunk.kind, scope: hunk.scope, old: { start: start.old, end: old }, new: { start: start.new, end: next } })
  })
  unchanged(Math.min(counts.old + 1 - old, counts.new + 1 - next))
  const links: DiffModel["links"] = {
    old: structure.moves.map(move => ({ line: move.before[0], label: `Moved to L${fileLine(excerpt, "new", move.after[0])}`, target: { side: "new", line: move.after[0] } })),
    new: structure.moves.map(move => ({ line: move.after[0], label: `Moved from L${fileLine(excerpt, "old", move.before[0])}`, target: { side: "old", line: move.before[0] } })),
  }
  return { entries, kinds, marks, links, hunks, changes }
}

/** The entries drawn with the folds `expanded` names opened. */
function visible(model: DiffModel, expanded: ReadonlySet<string>): Entry[] {
  return model.entries.flatMap(entry => entry.kind === "fold" && expanded.has(entry.key) ? entry.blocks : [entry])
}

const emptySide = (): SideLayout => ({ gaps: [], folds: [], headers: [] })

/** Both sides next to each other: each side takes gaps where the other has more rows, so
 * paired lines stay level. */
export function splitLayout(model: DiffModel, expanded: ReadonlySet<string>): Record<Side, SideLayout> {
  const sides = { old: emptySide(), new: emptySide() }
  for (const entry of visible(model, expanded)) {
    if (entry.kind === "fold") {
      for (const side of ["old", "new"] as const) sides[side].folds.push({ key: entry.key, label: entry.label, ...entry[side] })
      continue
    }
    if (entry.kind !== "change") continue
    const extra = (entry.new.end - entry.new.start) - (entry.old.end - entry.old.start)
    if (extra > 0) sides.old.gaps.push({ before: entry.old.end, rows: extra })
    if (extra < 0) sides.new.gaps.push({ before: entry.new.end, rows: -extra })
  }
  for (const hunk of model.hunks) for (const side of ["old", "new"] as const) sides[side].headers.push({ before: hunk[side].start, hunk: hunk.index })
  return sides
}

/** The new text with each change's old lines above its new ones. */
export function unifiedLayout(model: DiffModel, expanded: ReadonlySet<string>): UnifiedLayout {
  const layout: UnifiedLayout = { ...emptySide(), deleted: [], oldLines: new Map() }
  const oldLines = new Map<number, number>()
  for (const entry of visible(model, expanded)) {
    if (entry.kind === "fold") layout.folds.push({ key: entry.key, label: entry.label, ...entry.new })
    else if (entry.kind === "change") { if (entry.old.end > entry.old.start) layout.deleted.push({ before: entry.new.start, old: entry.old }) }
    else for (let line = entry.new.start; line < entry.new.end; line++) oldLines.set(line, entry.old.start + line - entry.new.start)
  }
  layout.oldLines = oldLines
  layout.headers = model.hunks.map(hunk => ({ before: hunk.new.start, hunk: hunk.index }))
  return layout
}

/** A line diff built here, for two texts no server compared. */
export function fallbackStructure(old: string, next: string): DiffStructure {
  const a = Text.of(old.split(LINE_BREAK))
  const b = Text.of(next.split(LINE_BREAK))
  const counts = { old: lineCount(old), new: lineCount(next) }
  const hunks: WireHunk[] = []
  const stat = { added: 0, removed: 0 }
  let hunk: WireHunk | null = null
  let oldEnd = 1
  let newEnd = 1
  const context = (count: number) => {
    for (let index = 0; index < count && hunk; index++) hunk.rows.push(["=", oldEnd++, newEnd++])
  }
  const spans = (doc: Text, line: number, from: number, changes: readonly { from: number; to: number }[]): WireSpan[] => {
    const { from: start, length } = doc.line(line)
    return changes.flatMap(change => {
      const left = Math.max(change.from + from, start) - start
      const right = Math.min(change.to + from, start + length) - start
      return right > left ? [[left, right, "c"] as WireSpan] : []
    })
  }
  for (const chunk of Chunk.build(a, b, { scanLimit: SCAN_LIMIT })) {
    const oldStart = a.lineAt(chunk.fromA).number
    const newStart = b.lineAt(chunk.fromB).number
    const oldLines = chunk.toA > chunk.fromA ? Math.min(a.lineAt(chunk.endA).number, counts.old) - oldStart + 1 : 0
    const newLines = chunk.toB > chunk.fromB ? Math.min(b.lineAt(chunk.endB).number, counts.new) - newStart + 1 : 0
    const between = oldStart - oldEnd
    if (hunk && between <= 2 * CONTEXT_LINES) context(between)
    else {
      context(Math.min(CONTEXT_LINES, between))
      const lead = Math.min(CONTEXT_LINES, oldStart - 1)
      oldEnd = oldStart - lead
      newEnd = newStart - lead
      hunk = { before_start: oldEnd, after_start: newEnd, kind: "Edited", folds: [], rows: [] }
      hunks.push(hunk)
      context(lead)
    }
    const inline = oldLines > 0 && newLines > 0
    const removed = inline ? chunk.changes.map(change => ({ from: change.fromA, to: change.toA })) : []
    const added = inline ? chunk.changes.map(change => ({ from: change.fromB, to: change.toB })) : []
    for (let line = oldStart; line < oldStart + oldLines; line++) hunk!.rows.push(["-", line, spans(a, line, chunk.fromA, removed)])
    for (let line = newStart; line < newStart + newLines; line++) hunk!.rows.push(["+", line, spans(b, line, chunk.fromB, added)])
    stat.removed += oldLines
    stat.added += newLines
    oldEnd = oldStart + oldLines
    newEnd = newStart + newLines
  }
  context(Math.min(CONTEXT_LINES, counts.old + 1 - oldEnd))
  return { version: 1, engine: CLIENT_ENGINE, stat, old_hash: "", new_hash: "", moves: [], hunks }
}
