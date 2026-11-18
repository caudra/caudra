import { Text } from "@codemirror/state"

import { parseConflicts } from "#web/workbench/conflict-markers"
import type { FileConflict, MergeRegion } from "@/workbench/schema"

/** Past this many line pairs a region is too large to look for a combination in. */
const MAX_COMBINATION_CELLS = 250_000

export type Side = "current" | "incoming"
export type LineRange = readonly [number, number]

/** What a conflict region holds in the Result: the base until a side is
 * accepted, the accepted sides in the order they were clicked, both sides'
 * edits composed, or text the user typed. */
export type Take = "base" | "current" | "incoming" | "current+incoming" | "incoming+current" | "combination" | "edited"

/** Each input's lines, split after every "\n" as the server splits them. */
export type Inputs = { base: string[]; current: string[]; incoming: string[] }

/** A conflict region's place in the Result, by the index of its region. */
export type Tracked = { index: number; lines: LineRange; take: Take }

export type Start = {
  text: string
  tracked: Tracked[]
  /** False when the hand-resolved text no longer shows where the regions are. */
  located: boolean
}

const SIDE_TAKES: Take[] = ["base", "current", "incoming", "current+incoming", "incoming+current"]

export function splitLines(text: string): string[] {
  return text === "" ? [] : text.split(/(?<=\n)/)
}

export function inputs(conflict: FileConflict): Inputs {
  return { base: splitLines(conflict.base ?? ""), current: splitLines(conflict.current ?? ""), incoming: splitLines(conflict.incoming ?? "") }
}

export function other(side: Side): Side {
  return side === "current" ? "incoming" : "current"
}

/** The sides `take` keeps, in order. */
export function sidesOf(take: Take): Side[] {
  switch (take) {
    case "current": case "incoming": return [take]
    case "current+incoming": return ["current", "incoming"]
    case "incoming+current": return ["incoming", "current"]
    default: return []
  }
}

function fromSides(sides: readonly Side[]): Take {
  return sides.length === 0 ? "base" : sides.join("+") as Take
}

/** Accepting a side adds it after the one already accepted; accepting it again takes it out. */
export function toggle(take: Take, side: Side): Take {
  const sides = sidesOf(take)
  return fromSides(sides.includes(side) ? sides.filter(kept => kept !== side) : [...sides, side])
}

/** Both sides, `first` first. */
export function both(first: Side): Take {
  return fromSides([first, other(first)])
}

const slice = (lines: string[], [start, end]: LineRange) => lines.slice(start, end)

function sideLines(region: MergeRegion, lines: Inputs, side: Side): string[] {
  return side === "current" ? slice(lines.current, region.ours) : slice(lines.incoming, region.theirs)
}

/** The text `take` makes of `region`, or null for one the user edited or
 * whose edits do not combine. */
export function taken(region: MergeRegion, lines: Inputs, take: Take): string | null {
  if (take === "edited") return null
  if (take === "combination") return combination(region, lines)
  if (take === "base") return slice(lines.base, region.base).join("")
  return sidesOf(take).flatMap(side => sideLines(region, lines, side)).join("")
}

/** What the server's automatic result holds for a region before anyone settles it. */
function automatic(region: MergeRegion, lines: Inputs): string[] {
  switch (region.kind) {
    case "ours": case "same": return slice(lines.current, region.ours)
    case "theirs": return slice(lines.incoming, region.theirs)
    default: return slice(lines.base, region.base)
  }
}

/** Each run of base lines `side` replaced, with what it put there. */
type Edit = { start: number; end: number; lines: string[] }

function edits(base: string[], side: string[]): Edit[] | null {
  const rows = base.length
  const columns = side.length
  if ((rows + 1) * (columns + 1) > MAX_COMBINATION_CELLS) return null
  const common = Array.from({ length: rows + 1 }, () => new Uint32Array(columns + 1))
  for (let row = rows - 1; row >= 0; row--) {
    for (let column = columns - 1; column >= 0; column--) {
      common[row]![column] = base[row] === side[column] ? common[row + 1]![column + 1]! + 1 : Math.max(common[row + 1]![column]!, common[row]![column + 1]!)
    }
  }
  const found: Edit[] = []
  let open: Edit | null = null
  let row = 0
  let column = 0
  const close = () => { if (open) found.push(open); open = null }
  while (row < rows || column < columns) {
    if (row < rows && column < columns && base[row] === side[column]) {
      close()
      row++
      column++
    } else if (column < columns && (row === rows || common[row]![column + 1]! >= common[row + 1]![column]!)) {
      open ??= { start: row, end: row, lines: [] }
      open.lines.push(side[column++]!)
    } else {
      open ??= { start: row, end: row, lines: [] }
      open.end = ++row
    }
  }
  close()
  return found
}

/** Both sides' edits of the region applied to its base, when no two of them
 * touch the same base lines or start at the same one, so neither is lost and
 * their order is plain; null otherwise. */
export function combination(region: MergeRegion, lines: Inputs): string | null {
  const base = slice(lines.base, region.base)
  const current = edits(base, sideLines(region, lines, "current"))
  const incoming = edits(base, sideLines(region, lines, "incoming"))
  if (current === null || incoming === null) return null
  const all = [...current, ...incoming].sort((a, b) => a.start - b.start)
  for (let index = 1; index < all.length; index++) {
    const [before, after] = [all[index - 1]!, all[index]!]
    if (after.start === before.start || after.start < before.end) return null
  }
  const result: string[] = []
  let at = 0
  for (const edit of all) {
    result.push(...base.slice(at, edit.start), ...edit.lines)
    at = edit.end
  }
  result.push(...base.slice(at))
  return result.join("")
}

/** What `text` in a conflict region's place says about it: the take that
 * makes exactly that text, else edited. */
export function classify(region: MergeRegion, lines: Inputs, text: string): Take {
  const take = SIDE_TAKES.find(candidate => taken(region, lines, candidate) === text)
  if (take !== undefined) return take
  return combination(region, lines) === text ? "combination" : "edited"
}

function find(haystack: string[], needle: string[], from: number): number {
  for (let start = from; start + needle.length <= haystack.length; start++) {
    if (needle.every((line, offset) => haystack[start + offset] === line)) return start
  }
  return -1
}

/** Where each conflict region sits in hand-resolved `text`: between the text
 * the regions around it hold. Null when some of that text is gone. */
function locate(regions: MergeRegion[], lines: Inputs, text: string[]): LineRange[] | null {
  const found: LineRange[] = []
  let cursor = 0
  let pending: number | null = null
  for (const region of regions) {
    if (region.kind === "conflict") {
      pending = cursor
      continue
    }
    const anchor = automatic(region, lines)
    const at = find(text, anchor, cursor)
    if (at < 0) return null
    if (pending !== null) found.push([pending, at])
    pending = null
    cursor = at + anchor.length
  }
  if (pending !== null) found.push([pending, text.length])
  return found
}

export function hasMarkers(text: string): boolean {
  return parseConflicts(Text.of(text.split("\n"))).length > 0
}

const conflictsOf = (conflict: FileConflict) => conflict.regions.flatMap((region, index) => region.kind === "conflict" ? [{ region, index }] : [])

/** Each conflict of `text`, a Result resolved by hand, with the take its text matches. */
export function track(conflict: FileConflict, text: string): Start {
  const lines = inputs(conflict)
  const split = splitLines(text)
  const ranges = locate(conflict.regions, lines, split)
  if (ranges === null) return { text, tracked: [], located: false }
  return {
    text,
    tracked: conflictsOf(conflict).map(({ region, index }, position) => ({ index, lines: ranges[position]!, take: classify(region, lines, slice(split, ranges[position]!).join("")) })),
    located: true,
  }
}

/** The Result an editor opens with, from `draft`, the file's text in this
 * page, which is `onDisk` while it is the file on disk. Text with conflict
 * markers, and the file on disk while it holds the current side, start from
 * the automatic merge with every conflict unresolved. Any other text is kept
 * as resolved by hand. */
export function starting(conflict: FileConflict, draft: string | null, onDisk: boolean): Start {
  if (draft === null || hasMarkers(draft) || (onDisk && draft === conflict.current)) {
    return { text: conflict.auto_result ?? "", tracked: conflictsOf(conflict).map(({ region, index }) => ({ index, lines: region.result, take: "base" })), located: true }
  }
  return track(conflict, draft)
}

export function unresolved(takes: readonly Take[]): number {
  return takes.filter(take => take === "base").length
}

/** Maps `line` in one pane to another through matching anchor lines, in
 * order: between two anchors it moves in proportion. */
export function mapLine(from: readonly number[], to: readonly number[], line: number): number {
  for (let index = 1; index < from.length; index++) {
    const [start, end] = [from[index - 1]!, from[index]!]
    if (line > end) continue
    const span = end - start
    return to[index - 1]! + (span > 0 ? (line - start) / span : 0) * (to[index]! - to[index - 1]!)
  }
  return to.at(-1)! + line - from.at(-1)!
}
