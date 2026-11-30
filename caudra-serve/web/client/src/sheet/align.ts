/** One line of two aligned sequences, by index: in both, only in the old (deleted), or only in the
 * new (inserted). A pair whose items differ is a line changed in place. */
export type Pair = { old: number | null; new: number | null }
/** Whether the old line `old` and the new line `next` are one line changed in place. */
export type Similar = (old: number, next: number) => boolean

/** The most cells of a table a stretch fills to find its longest common run. A longer stretch
 * pairs its lines in order. */
const MAX_TABLE = 250_000

type Stretch = { oldStart: number; oldEnd: number; newStart: number; newEnd: number }
type Between = (stretch: Stretch) => void

/** `old` and `next` aligned as a patience diff does: common ends first, then lines unique on both
 * sides as anchors, then the longest common run of what lies between. The lines left between two
 * matches pair as the longest run of `similar` ones, and what is left between those pairs in
 * order, the lines one side has over the other standing as deleted, then inserted. */
export function alignLines(old: readonly string[], next: readonly string[], similar?: Similar): Pair[] {
  const pairs: Pair[] = []
  const exact: Similar = (oldIndex, newIndex) => old[oldIndex] === next[newIndex]
  const inOrder: Between = ({ oldStart, oldEnd, newStart, newEnd }) => {
    const paired = Math.min(oldEnd - oldStart, newEnd - newStart)
    for (let offset = 0; offset < paired; offset++) pairs.push({ old: oldStart + offset, new: newStart + offset })
    for (let index = oldStart + paired; index < oldEnd; index++) pairs.push({ old: index, new: null })
    for (let index = newStart + paired; index < newEnd; index++) pairs.push({ old: null, new: index })
  }
  const unmatched: Between = stretch => (similar && fits(stretch) ? common(similar, stretch, inOrder, pairs) : inOrder(stretch))
  const walk = ({ oldStart, oldEnd, newStart, newEnd }: Stretch) => {
    while (oldStart < oldEnd && newStart < newEnd && exact(oldStart, newStart)) pairs.push({ old: oldStart++, new: newStart++ })
    const tail: Pair[] = []
    while (oldEnd > oldStart && newEnd > newStart && exact(oldEnd - 1, newEnd - 1)) tail.push({ old: --oldEnd, new: --newEnd })
    const stretch = { oldStart, oldEnd, newStart, newEnd }
    const anchors = uniqueAnchors(old, next, stretch)
    if (anchors.length > 0) {
      for (const anchor of anchors) {
        walk({ oldStart, oldEnd: anchor.old, newStart, newEnd: anchor.new })
        pairs.push(anchor)
        oldStart = anchor.old + 1
        newStart = anchor.new + 1
      }
      walk({ oldStart, oldEnd, newStart, newEnd })
    } else if (fits(stretch)) common(exact, stretch, unmatched, pairs)
    else unmatched(stretch)
    for (let index = tail.length - 1; index >= 0; index--) pairs.push(tail[index])
  }
  walk({ oldStart: 0, oldEnd: old.length, newStart: 0, newEnd: next.length })
  return pairs
}

const fits = ({ oldStart, oldEnd, newStart, newEnd }: Stretch) => (oldEnd - oldStart) * (newEnd - newStart) <= MAX_TABLE

/** The lines found once on each side of `stretch`, as the longest run of them in the same order on
 * both. */
function uniqueAnchors(old: readonly string[], next: readonly string[], { oldStart, oldEnd, newStart, newEnd }: Stretch): { old: number; new: number }[] {
  const counts = new Map<string, { old: number; next: number; at: number }>()
  for (let index = oldStart; index < oldEnd; index++) {
    const known = counts.get(old[index])
    if (known) known.old++
    else counts.set(old[index], { old: 1, next: 0, at: index })
  }
  for (let index = newStart; index < newEnd; index++) {
    const known = counts.get(next[index])
    if (known) known.next++
  }
  const found: { old: number; new: number }[] = []
  for (let index = newStart; index < newEnd; index++) {
    const known = counts.get(next[index])
    if (known?.old === 1 && known.next === 1) found.push({ old: known.at, new: index })
  }
  return increasingRun(found.sort((a, b) => a.old - b.old))
}

/** The longest run of `bounds`, sorted by old index, whose new indexes increase too. */
function increasingRun<Bound extends { new: number }>(bounds: Bound[]): Bound[] {
  const tops: number[] = []
  const previous = new Int32Array(bounds.length)
  bounds.forEach((bound, index) => {
    let low = 0
    let high = tops.length
    while (low < high) {
      const middle = (low + high) >> 1
      if (bounds[tops[middle]].new < bound.new) low = middle + 1
      else high = middle
    }
    previous[index] = low > 0 ? tops[low - 1] : -1
    tops[low] = index
  })
  const run: Bound[] = []
  for (let index = tops.at(-1) ?? -1; index >= 0; index = previous[index]) run.push(bounds[index])
  return run.reverse()
}

/** The longest run of lines of `stretch` that `same` pairs, from a table of the runs every pair of
 * suffixes shares, with what lies between two of them handed to `between`. */
function common(same: Similar, { oldStart, oldEnd, newStart, newEnd }: Stretch, between: Between, pairs: Pair[]) {
  const rows = oldEnd - oldStart
  const columns = newEnd - newStart
  const width = columns + 1
  const table = new Uint32Array((rows + 1) * width)
  for (let row = rows - 1; row >= 0; row--)
    for (let column = columns - 1; column >= 0; column--)
      table[row * width + column] = same(oldStart + row, newStart + column)
        ? table[(row + 1) * width + column + 1] + 1
        : Math.max(table[(row + 1) * width + column], table[row * width + column + 1])
  let [row, column, fromRow, fromColumn] = [0, 0, 0, 0]
  while (row < rows && column < columns) {
    if (same(oldStart + row, newStart + column)) {
      between({ oldStart: oldStart + fromRow, oldEnd: oldStart + row, newStart: newStart + fromColumn, newEnd: newStart + column })
      pairs.push({ old: oldStart + row++, new: newStart + column++ })
      ;[fromRow, fromColumn] = [row, column]
    } else if (table[(row + 1) * width + column] >= table[row * width + column + 1]) row++
    else column++
  }
  between({ oldStart: oldStart + fromRow, oldEnd, newStart: newStart + fromColumn, newEnd })
}
