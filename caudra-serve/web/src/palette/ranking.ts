import type { ListedSession } from "@/sessions/api"
import { visitScore, type Visits } from "@/sessions/visits"

const EXACT_TITLE = 30

export function rankSessions(
  rows: ListedSession[],
  query: string,
  visits: Visits,
  now = Date.now()
): ListedSession[] {
  const words = query.toLowerCase().trim().split(/\s+/).filter(Boolean)
  return rows
    .filter((row) => row.archivedAt == null)
    .map((row, index) => {
      const title = (row.title || row.name).toLowerCase()
      const text = `${title} ${row.cwd.toLowerCase()}`
      if (!words.every((word) => text.includes(word))) return null
      const visit = Object.hasOwn(visits, row.id) ? visits[row.id] : undefined
      const last = visit?.last ?? (row.updatedAt ? Date.parse(row.updatedAt) : 0)
      const exact = words.length && title === query.trim().toLowerCase() ? EXACT_TITLE : 0
      return { row, index, score: exact + visitScore(last, visit?.count ?? 0, now) }
    })
    .filter((row) => row !== null)
    .sort((a, b) => b.score - a.score || a.index - b.index)
    .map((result) => result.row)
}
