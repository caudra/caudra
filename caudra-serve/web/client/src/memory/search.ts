import type { CollectionHit, Highlights, MemorySearchReply, NoteHit } from "@/memory/api"

/** A run of a match's text, marked where the query hit it. */
export interface TextPart {
  text: string
  marked: boolean
}

/** `text` cut at `highlights`, sorted half-open UTF-16 ranges, which a JavaScript string indexes in the same units. A
 * range that overlaps the one before or runs past the end is clipped. */
export function highlightParts(text: string, highlights: Highlights): TextPart[] {
  const parts: TextPart[] = []
  let at = 0
  for (const [start, end] of highlights) {
    const from = Math.max(start, at)
    const to = Math.min(end, text.length)
    if (to <= from) continue
    if (from > at) parts.push({ text: text.slice(at, from), marked: false })
    parts.push({ text: text.slice(from, to), marked: true })
    at = to
  }
  if (at < text.length) parts.push({ text: text.slice(at), marked: false })
  return parts
}

/** One row of the quick search's results, collections first. */
export type SearchResult = { kind: "collection"; hit: CollectionHit } | { kind: "note"; hit: NoteHit }

export const searchResults = (reply: MemorySearchReply | null): SearchResult[] =>
  reply === null ? [] : [...reply.collections.map((hit) => ({ kind: "collection" as const, hit })), ...reply.notes.map((hit) => ({ kind: "note" as const, hit }))]

export const resultKey = (result: SearchResult) => (result.kind === "collection" ? `c/${result.hit.id}` : `n/${result.hit.collection}/${result.hit.name}`)

const STEPS: Record<string, number> = { ArrowDown: 1, ArrowUp: -1 }

/** The row a key moves the active one to, wrapping at either end, or null for a key that moves none. */
export function movedActive(active: number, count: number, key: string): number | null {
  const step = STEPS[key]
  if (step === undefined || count === 0) return null
  return (active + step + count) % count
}
