import { breaksUpTo, COUNTED_LINES, type Counted } from "@/chat/budget"

export type DiffLine = { kind: "same" | "added" | "removed"; text: string }

/** Past this many characters on both sides together, this many lines on
 * either side, or this many line pairs, a diff lists the old file removed
 * and the new one added instead of comparing them, and splits neither. So
 * does a diff with an empty side, which a comparison could only list. */
export const MAX_DIFF_CHARS = 2 * 1024 * 1024
export const MAX_DIFF_LINES = 20_000
const MAX_CELLS = 4_000_000

/** The lines of `text`, where a final line break ends the last line rather
 * than starting an empty one. */
function linesOf(text: string): string[] {
  return text === "" ? [] : text.replace(/\n$/, "").split("\n")
}

/** How many lines `linesOf(text)` would hold, without splitting, counted
 * only as far as `COUNTED_LINES` line breaks. */
function lineTotal(text: string): { total: number; uncounted: boolean } {
  const breaks = breaksUpTo(text, COUNTED_LINES)
  return { total: text === "" ? 0 : breaks + (text.endsWith("\n") ? 0 : 1), uncounted: breaks > COUNTED_LINES }
}

/** Whether `text` holds more than `cap` lines, read only as far as it takes
 * to tell. */
function linesPast(text: string, cap: number): boolean {
  return breaksUpTo(text, cap) >= cap
}

/** The lines of `text`, read one at a time as `kind`. */
function* lazyLines(text: string, kind: DiffLine["kind"]): Generator<DiffLine> {
  const end = text.endsWith("\n") ? text.length - 1 : text.length
  for (let start = 0; start <= end && text !== ""; ) {
    const stop = text.indexOf("\n", start)
    const lineEnd = stop === -1 ? end : stop
    yield { kind, text: text.slice(start, lineEnd) }
    start = lineEnd + 1
  }
}

export type Listing = Counted<DiffLine>

/** The old file's lines removed, then the new file's added, read lazily
 * each time a page is read. */
export function listing(before: string, after: string): Listing {
  const removed = lineTotal(before)
  const added = lineTotal(after)
  return {
    lines: {
      *[Symbol.iterator]() {
        yield* lazyLines(before, "removed")
        yield* lazyLines(after, "added")
      },
    },
    total: removed.total + added.total,
    uncounted: removed.uncounted || added.uncounted,
  }
}

/** A line diff of `before` and `after`, removals before additions, or the
 * plain listing when they are too big to compare. Lines are compared as
 * numbers, one per distinct line, so long equal lines cost one lookup each. */
export function lineDiff(before: string, after: string): Listing {
  if (
    before === "" ||
    after === "" ||
    before.length + after.length > MAX_DIFF_CHARS ||
    linesPast(before, MAX_DIFF_LINES) ||
    linesPast(after, MAX_DIFF_LINES)
  ) {
    return listing(before, after)
  }
  const old = linesOf(before)
  const next = linesOf(after)
  if (old.length * next.length > MAX_CELLS) {
    return listing(before, after)
  }
  const ids = new Map<string, number>()
  const idOf = (line: string) => {
    let id = ids.get(line)
    if (id === undefined) {
      id = ids.size
      ids.set(line, id)
    }
    return id
  }
  const oldIds = Int32Array.from(old, idOf)
  const nextIds = Int32Array.from(next, idOf)
  const width = next.length + 1
  const common = new Uint32Array((old.length + 1) * width)
  for (let i = old.length - 1; i >= 0; i--) {
    for (let j = next.length - 1; j >= 0; j--) {
      common[i * width + j] =
        oldIds[i] === nextIds[j]
          ? common[(i + 1) * width + j + 1]! + 1
          : Math.max(common[(i + 1) * width + j]!, common[i * width + j + 1]!)
    }
  }
  const lines: DiffLine[] = []
  let i = 0
  let j = 0
  while (i < old.length || j < next.length) {
    if (i < old.length && j < next.length && oldIds[i] === nextIds[j]) {
      lines.push({ kind: "same", text: old[i++]! })
      j++
    } else if (
      j === next.length ||
      (i < old.length && common[(i + 1) * width + j]! >= common[i * width + j + 1]!)
    ) {
      lines.push({ kind: "removed", text: old[i++]! })
    } else {
      lines.push({ kind: "added", text: next[j++]! })
    }
  }
  return { lines, total: lines.length, uncounted: false }
}
