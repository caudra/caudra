import type { OutputOf } from "@/chat/tools/output"

/** The inline flag a Rust pattern turns case off with, which JavaScript takes as a flag instead. */
const IGNORE_CASE = "(?i)"
/** Past this many characters a line shows unmarked. */
export const MAX_MARKED_LINE = 2_000
/** Marks drawn in one line at most. */
export const MAX_MARKS_PER_LINE = 50
/** Matching lines a body marks at most, the first ones in order. */
export const MAX_MARKED_LINES = 500
/** Lines a search body draws across all its files at first, and again each time the reader asks for more. */
export const GREP_LINES = 200
/** What lets a pattern repeat or refer back, the only ways its matching outgrows the pattern times the line. */
const REPETITION = new Set(["*", "+", "?", "{"])
const BACKREFERENCE = /[1-9k]/

type Grep = OutputOf<"GrepResult">
type GraphRow = OutputOf<"SourceCodeGraph">["rows"][number]
export type GrepLine = Grep["entries"][number]["groups"][number]["lines"][number]

/** What the pattern matched in a line, and where in the line it starts. */
export interface Mark {
  mark: string
  at: number
}

function plural(count: number, one: string, many: string): string {
  return `${count.toLocaleString()} ${count === 1 ? one : many}`
}

/** Whether `source` has no quantifier and no backreference, which keeps a
 * backtracking match within its length times the line's. Read
 * conservatively: a quantifier character inside a class counts too. */
function boundedPattern(source: string): boolean {
  for (let at = 0; at < source.length; at++) {
    if (source[at] === "\\") {
      at++
      if (BACKREFERENCE.test(source[at] ?? "")) return false
    } else if (REPETITION.has(source[at]!)) return false
  }
  return true
}

/** The pattern a search ran, as a JavaScript expression that finds the same
 * text, where it can and where matching it here is sure to stay quick. */
export function matcherOf(input: unknown): RegExp | null {
  const pattern = typeof input === "object" && input !== null && "pattern" in input && typeof input.pattern === "string" ? input.pattern : ""
  const ignoreCase = pattern.startsWith(IGNORE_CASE)
  const source = ignoreCase ? pattern.slice(IGNORE_CASE.length) : pattern
  if (source === "" || !boundedPattern(source)) return null
  try {
    return new RegExp(source, ignoreCase ? "gi" : "g")
  } catch {
    return null
  }
}

/** `text` split around the first marks of what `matcher` finds in it, or
 * whole where it finds nothing or the line is too long to read. */
export function markedPieces(text: string, matcher: RegExp): (string | Mark)[] {
  if (text.length > MAX_MARKED_LINE) return [text]
  const pieces: (string | Mark)[] = []
  let at = 0
  for (const match of text.matchAll(matcher)) {
    if (match[0] === "") continue
    pieces.push(text.slice(at, match.index), { mark: match[0], at: match.index })
    at = match.index + match[0].length
    if (pieces.length / 2 >= MAX_MARKS_PER_LINE) break
  }
  return at === 0 ? [text] : [...pieces, text.slice(at)]
}

/** The matching lines a body marks: the first few, so a huge result costs no more than a page of them. */
export function markedLines(value: Grep): Set<GrepLine> {
  const lines = new Set<GrepLine>()
  for (const entry of value.entries)
    for (const group of entry.groups)
      for (const line of group.lines) {
        if (lines.size === MAX_MARKED_LINES) return lines
        if (line.is_match) lines.add(line)
      }
  return lines
}

/** The files and groups of `value` holding its first `budget` lines in all,
 * each line the one the result holds, and how many lines are left past them. */
export function grepPage(value: Grep, budget: number): { entries: Grep["entries"]; hidden: number } {
  const entries: Grep["entries"] = []
  let left = budget
  let hidden = 0
  for (const entry of value.entries) {
    const shown = left > 0
    const groups: Grep["entries"][number]["groups"] = []
    for (const group of entry.groups) {
      const lines = group.lines.slice(0, left)
      hidden += group.lines.length - lines.length
      left -= lines.length
      if (lines.length > 0) groups.push({ lines })
    }
    if (shown) entries.push({ ...entry, groups })
  }
  return { entries, hidden }
}

/** How many lines a search matched in how many files, and where it stopped looking. */
export function searchCounts(value: Grep): string {
  const matches = value.entries.reduce((sum, entry) => sum + entry.groups.reduce((lines, group) => lines + group.lines.filter((line) => line.is_match).length, 0), 0)
  const capped = value.capped ? ` · capped after ${plural(value.capped.files_scanned, "file", "files")} searched` : ""
  return `${plural(matches, "match", "matches")} in ${plural(value.entries.length, "file", "files")}${capped}`
}

/** Where a source graph row sits, and how it is called. */
export function graphRowDetail(row: GraphRow): string {
  const inbound = row.inbound === undefined ? "" : ` · ${plural(row.inbound, "caller", "callers")}`
  const outbound = row.outbound === undefined ? "" : ` · ${plural(row.outbound, "call", "calls")}`
  return `${row.path}:${row.line_start}–${row.line_end}${inbound}${outbound}${row.test_scope ? " · test" : ""}`
}
