import type { GraphItem } from "../graph/use-graph"

const MIN_HASH_PREFIX = 4
const HEX = /^[0-9a-f]+$/i

export type Search = { query: string; caseSensitive: boolean }
export type Segment = { text: string; match: boolean }

function contains(text: string, { query, caseSensitive }: Search): boolean {
  return caseSensitive ? text.includes(query) : text.toLowerCase().includes(query.toLowerCase())
}

/** Whether the commit's message, author or email holds the query, or its hash starts with it. */
export function itemMatches({ commit }: GraphItem, search: Search): boolean {
  if (!commit || !search.query) return false
  const { query } = search
  if (query.length >= MIN_HASH_PREFIX && HEX.test(query) && commit.id.startsWith(query.toLowerCase())) return true
  return [commit.summary, commit.body ?? "", commit.author, commit.email].some(text => contains(text, search))
}

/** The indices of the items that match, in order. */
export function searchMatches(items: readonly GraphItem[], search: Search): number[] {
  if (!search.query) return []
  return items.flatMap((item, index) => itemMatches(item, search) ? [index] : [])
}

/** The match after, or before, the item at `current`, wrapping around; the
 * first or last when nothing is current. */
export function stepMatch(matches: readonly number[], current: number | null, direction: 1 | -1): number | null {
  if (matches.length === 0) return null
  if (current === null) return direction === 1 ? matches[0]! : matches.at(-1)!
  const next = direction === 1 ? matches.find(index => index > current) : matches.findLast(index => index < current)
  return next ?? (direction === 1 ? matches[0]! : matches.at(-1)!)
}

/** Where `current` stands among the matches, from 1, or 0 when it is none of them. */
export function matchPosition(matches: readonly number[], current: number | null): number {
  return current === null ? 0 : matches.indexOf(current) + 1
}

/** `text` cut where the query appears in it, for highlighting. */
export function highlight(text: string, search: Search): Segment[] {
  if (!search.query) return [{ text, match: false }]
  const haystack = search.caseSensitive ? text : text.toLowerCase()
  const needle = search.caseSensitive ? search.query : search.query.toLowerCase()
  const segments: Segment[] = []
  let from = 0
  for (let at = haystack.indexOf(needle); at >= 0; at = haystack.indexOf(needle, from)) {
    if (at > from) segments.push({ text: text.slice(from, at), match: false })
    segments.push({ text: text.slice(at, at + needle.length), match: true })
    from = at + needle.length
  }
  if (from < text.length) segments.push({ text: text.slice(from), match: false })
  return segments
}
