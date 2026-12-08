import { Chunk, diff } from "@codemirror/merge"
import { Text } from "@codemirror/state"

import type { FileDiff } from "@/workbench/schema"

/** Lines of context a browser-built structure keeps around each change, as the server does. */
const CONTEXT_LINES = 3
/** The shortest run of unchanged lines outside every hunk that folds behind an expander. */
const MIN_UNCHANGED_FOLD = 4
const SCAN_LIMIT = 500
/** `lineStat` stands each distinct line for one UTF-16 code unit, skipping the surrogates, which the diff keeps paired. */
const SURROGATES_START = 0xd800
const SURROGATES = 0x800
const LINE_SYMBOLS = 0x10000 - SURROGATES
const LINE_BREAK = /\r?\n/
const FINAL_BREAK = /\r?\n$/
/** Changed spans read as one change when nothing but whitespace and at most this many other
 * characters without letters or digits part them: the `.` of a member access, the `().` of a
 * chained call, the `::` of a path, the `", "` between two strings. A longer run of punctuation,
 * such as `) => {`, is structure the change kept. */
const MAX_JOINED_PUNCTUATION = 3
const WORD_CHARACTER = /[\p{L}\p{N}_]/u
const WHITESPACE = /\s/g
const SIDES = ["old", "new"] as const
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
  parser_fault: "the parser failed on this file",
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
  /** `opening` when the gap starts its hunk, below the hunk's header rather than above it. */
  gaps: { before: number; rows: number; opening: boolean }[]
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

const joins = (gap: string) => !WORD_CHARACTER.test(gap) && gap.replace(WHITESPACE, "").length <= MAX_JOINED_PUNCTUATION

/** One line's spans as drawn: neighbours of a kind joined across a short plain gap, and no
 * changed spans on a line without a counterpart or whose every word changed, so a run of
 * wholly changed lines reads as one block. */
export function emphasis(text: string, marks: readonly Mark[], paired: boolean): Mark[] {
  const joined: Mark[] = []
  for (const mark of marks.toSorted((a, b) => a.from - b.from)) {
    const last = joined.at(-1)
    if (last?.kind === mark.kind && (mark.from <= last.to || joins(text.slice(last.to, mark.from)))) last.to = Math.max(last.to, mark.to)
    else joined.push({ ...mark })
  }
  const changed = joined.filter(mark => mark.kind === "changed")
  const rest = changed.reduceRight((left, mark) => left.slice(0, mark.from) + left.slice(mark.to), text)
  const whole = changed.some(mark => WORD_CHARACTER.test(text.slice(mark.from, mark.to))) && !WORD_CHARACTER.test(rest)
  return paired && !whole ? joined : joined.filter(mark => mark.kind !== "changed")
}

export function diffModel(structure: DiffStructure, texts: Record<Side, string>, excerpt?: Excerpt): DiffModel {
  const counts = { old: lineCount(texts.old), new: lineCount(texts.new) }
  const kinds = { old: new Map<number, LineKind>(), new: new Map<number, LineKind>() }
  const spans = { old: new Map<number, Mark[]>(), new: new Map<number, Mark[]>() }
  const entries: Entry[] = []
  const hunks: HunkRef[] = []
  const changes: DiffModel["changes"] = []
  const moved = (side: Side, line: number) => structure.moves.some(move => {
    const [start, end] = side === "old" ? move.before : move.after
    return line >= start && line < end
  })
  const paint = (side: Side, line: number, wire: WireSpan[]) => {
    if (wire.length) spans[side].set(line, wire.map(([from, to, kind]) => ({ line, from, to, kind: kind === "c" ? "changed" : kind === "w" ? "whitespace" : "moved" })))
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
  const unpaired = { old: new Set<number>(), new: new Set<number>() }
  for (const block of entries.flatMap(entry => entry.kind === "fold" ? entry.blocks : [entry])) {
    if (block.kind !== "change" || (block.old.end > block.old.start && block.new.end > block.new.start)) continue
    for (const side of SIDES) for (let line = block[side].start; line < block[side].end; line++) unpaired[side].add(line)
  }
  const drawn = (side: Side) => {
    const lines = withoutFinalBreak(texts[side]).split(LINE_BREAK)
    return [...spans[side]].flatMap(([line, own]) => emphasis(lines[line - 1] ?? "", own, !unpaired[side].has(line)))
  }
  const marks = { old: drawn("old"), new: drawn("new") }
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
const hunkStarts = (model: DiffModel) => ({ old: new Set(model.hunks.map(hunk => hunk.old.start)), new: new Set(model.hunks.map(hunk => hunk.new.start)) })

/** Both sides next to each other: each side takes gaps where the other has more rows, so
 * paired lines stay level. */
export function splitLayout(model: DiffModel, expanded: ReadonlySet<string>): Record<Side, SideLayout> {
  const sides = { old: emptySide(), new: emptySide() }
  const starts = hunkStarts(model)
  const gap = (side: Side, { start, end }: Lines, rows: number) => sides[side].gaps.push({ before: end, rows, opening: start === end && starts[side].has(start) })
  for (const entry of visible(model, expanded)) {
    if (entry.kind === "fold") {
      for (const side of SIDES) sides[side].folds.push({ key: entry.key, label: entry.label, ...entry[side] })
      continue
    }
    if (entry.kind !== "change") continue
    const extra = (entry.new.end - entry.new.start) - (entry.old.end - entry.old.start)
    if (extra > 0) gap("old", entry.old, extra)
    if (extra < 0) gap("new", entry.new, -extra)
  }
  for (const hunk of model.hunks) for (const side of SIDES) sides[side].headers.push({ before: hunk[side].start, hunk: hunk.index })
  return sides
}

/** Lines of both sides that start level with each other. */
export type Anchor = Record<Side, number>
/** Where wrapped split sides line up: every pair of lines both sides keep, then the line past
 * each side's end, last. The rows between two anchors are a change or a fold. */
export type Alignment = { anchors: Anchor[]; starts: Record<Side, ReadonlySet<number>> }

export function splitAlignment(model: DiffModel, expanded: ReadonlySet<string>): Alignment {
  const anchors: Anchor[] = []
  const end = { old: 1, new: 1 }
  for (const entry of visible(model, expanded)) {
    if (entry.kind === "same" || entry.kind === "reindent") {
      for (let offset = 0; offset < entry.new.end - entry.new.start; offset++) anchors.push({ old: entry.old.start + offset, new: entry.new.start + offset })
    }
    end.old = entry.old.end
    end.new = entry.new.end
  }
  anchors.push(end)
  return { anchors, starts: hunkStarts(model) }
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

/** Lines added and removed from `old` to `next`, from a diff of whole lines, which costs far less than
 * `fallbackStructure` on a large file. */
export function lineStat(old: string, next: string): DiffStructure["stat"] {
  const symbols = new Map<string, string>()
  const encode = (text: string) =>
    (text === "" ? [] : withoutFinalBreak(text).split(LINE_BREAK)).map(line => {
      let symbol = symbols.get(line)
      if (symbol === undefined) {
        const index = symbols.size
        symbol = String.fromCharCode(index < SURROGATES_START ? index : index + SURROGATES)
        symbols.set(line, symbol)
      }
      return symbol
    }).join("")
  const a = encode(old)
  const b = encode(next)
  if (symbols.size > LINE_SYMBOLS) return fallbackStructure(old, next).stat
  const stat = { added: 0, removed: 0 }
  for (const change of diff(a, b, { scanLimit: SCAN_LIMIT })) {
    stat.removed += change.toA - change.fromA
    stat.added += change.toB - change.fromB
  }
  return stat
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
