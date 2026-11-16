import type { Board, BoardCard, Place } from "./api"

/** Chip colours from the theme's chart palette, so labels read in light and dark themes. */
export const LABEL_TONES = [
  "border-chart-1/50 bg-chart-1/15",
  "border-chart-2/50 bg-chart-2/15",
  "border-chart-3/50 bg-chart-3/15",
  "border-chart-4/50 bg-chart-4/15",
  "border-chart-5/50 bg-chart-5/15",
] as const
const FNV_OFFSET = 0x811c9dc5
const FNV_PRIME = 0x01000193

/** Which cards a board shows. `session` keeps the cards linked to that session. */
export interface BoardFilter {
  query: string
  labels: string[]
  archived: boolean
  session: string | null
}

export const NO_FILTER: BoardFilter = { query: "", labels: [], archived: false, session: null }

/** The tone of `label`, the same for the same text wherever it shows. */
export function labelTone(label: string): (typeof LABEL_TONES)[number] {
  let hash = FNV_OFFSET
  for (const char of label.toLowerCase()) hash = Math.imul(hash ^ char.codePointAt(0)!, FNV_PRIME) >>> 0
  return LABEL_TONES[hash % LABEL_TONES.length]!
}

/** Whether `filter` shows `card`: every word of its query in the title or
 * description, any of its labels, and archived cards only when asked. */
export function shows(filter: BoardFilter, card: BoardCard): boolean {
  if (card.archivedAt !== null && !filter.archived) return false
  if (filter.labels.length > 0 && !filter.labels.some(label => card.labels.includes(label))) return false
  if (filter.session !== null && !card.sessions.some(link => link.session === filter.session)) return false
  const text = `${card.title}\n${card.description}`.toLowerCase()
  return filter.query.toLowerCase().split(/\s+/).every(word => text.includes(word))
}

/** Whether `filter` hides any card. */
export function filtering(filter: BoardFilter): boolean {
  return filter.query.trim() !== "" || filter.labels.length > 0 || filter.archived !== NO_FILTER.archived || filter.session !== null
}

/** Every label on the board, sorted. */
export function boardLabels(cards: BoardCard[]): string[] {
  return [...new Set(cards.flatMap(card => card.labels))].sort((a, b) => a.localeCompare(b))
}

/** Where `moving` goes when dropped at `index` among `ids`, counted as they
 * show with `moving` still among them, or null when it would not move. */
export function dropPlace(ids: string[], moving: string, index: number): Place | null {
  const from = ids.indexOf(moving)
  if (from >= 0 && (index === from || index === from + 1)) return null
  const rest = ids.filter(id => id !== moving)
  const at = from >= 0 && from < index ? index - 1 : index
  if (rest.length === 0) return {}
  return at >= rest.length ? { after: rest.at(-1)! } : { before: rest[at]! }
}

/** Where `id` goes one step toward `step` among `ids`, or null at the edge. */
export function stepPlace(ids: string[], id: string, step: -1 | 1): Place | null {
  const target = ids[ids.indexOf(id) + step]
  if (target === undefined || !ids.includes(id)) return null
  return step < 0 ? { before: target } : { after: target }
}

/** `items` with `moved` where `place` says, or at `end` when it names no sibling there. */
function placed<T extends { id: string }>(items: T[], moved: T, place: Place, end: number): T[] {
  const rest = items.filter(item => item.id !== moved.id)
  const anchor = place.before ?? place.after
  const found = anchor === undefined ? -1 : rest.findIndex(item => item.id === anchor)
  const at = found < 0 ? Math.min(end, rest.length) : place.before !== undefined ? found : found + 1
  return [...rest.slice(0, at), moved, ...rest.slice(at)]
}

/** The board once `card` moved to `place` in `lane`, to show until the server answers. */
export function movedCard(board: Board, card: string, lane: string, place: Place): Board {
  const moving = board.cards.find(item => item.id === card)
  if (moving === undefined) return board
  const rest = board.cards.filter(item => item.id !== card)
  const last = rest.findLastIndex(item => item.lane === lane)
  return { ...board, cards: placed(board.cards, { ...moving, lane }, place, last < 0 ? rest.length : last + 1) }
}

/** The board once `lane` moved to `place`, to show until the server answers. */
export function movedLane(board: Board, lane: string, place: Place): Board {
  const moving = board.lanes.find(item => item.id === lane)
  return moving === undefined ? board : { ...board, lanes: placed(board.lanes, moving, place, board.lanes.length) }
}

/** `labels` with `label` added once, trimmed, or as they are when it is blank or there already. */
export function withLabel(labels: string[], label: string): string[] {
  const trimmed = label.trim()
  return trimmed === "" || labels.includes(trimmed) ? labels : [...labels, trimmed]
}
