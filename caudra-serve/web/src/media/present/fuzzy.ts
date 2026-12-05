/** What a letter matched right after the previous match scores, over a lone one. */
const RUN_BONUS = 4
/** What a letter matched at the start of a word scores, over one inside it. */
const WORD_START_BONUS = 3
const WORD_START = /[\s\-_.:/]/
/** What each letter before a match costs, so an earlier match breaks a tie. */
const POSITION_COST = 0.01

/** How well `query` matches `text` as letters it holds in order, case aside, or null when it holds
 * them in no order. Runs of letters and the starts of words score higher, and an earlier match
 * breaks a tie. */
export function fuzzyScore(query: string, text: string): number | null {
  const wanted = query.toLowerCase().replace(/\s+/g, "")
  const haystack = text.toLowerCase()
  let score = 0
  let from = 0
  let previous = -2
  for (const letter of wanted) {
    const at = haystack.indexOf(letter, from)
    if (at < 0) return null
    score += 1 + (at === previous + 1 ? RUN_BONUS : 0) + (at === 0 || WORD_START.test(haystack[at - 1]!) ? WORD_START_BONUS : 0) - at * POSITION_COST
    previous = at
    from = at + 1
  }
  return score
}

/** The indexes of `labels` that `query` matches, best first: the label numbered `query` when it is a
 * number, then the rest by `fuzzyScore`; every label in order for an empty query. Each label is a
 * slide's "N Title". */
export function fuzzyRank(query: string, labels: readonly string[]): number[] {
  const trimmed = query.trim()
  if (trimmed === "") return labels.map((_, index) => index)
  const numbered = /^\d+$/.test(trimmed) ? Number(trimmed) - 1 : -1
  return labels
    .flatMap((label, index) => {
      if (index === numbered) return [{ index, score: Number.POSITIVE_INFINITY }]
      const score = fuzzyScore(trimmed, label)
      return score === null ? [] : [{ index, score }]
    })
    .sort((a, b) => b.score - a.score || a.index - b.index)
    .map(({ index }) => index)
}
