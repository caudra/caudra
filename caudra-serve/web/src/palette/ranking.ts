import type { ListedSession } from "@/sessions/api"

export const VISITS_KEY = "caudra.session-visits"
const VISIT_LIMIT = 200
const DAY_MS = 86_400_000
export type Visits = Record<string, { count: number; last: number }>
type Storage = Pick<globalThis.Storage, "getItem" | "setItem">

export function readVisits(storage: Storage): Visits {
  try {
    const value: unknown = JSON.parse(storage.getItem(VISITS_KEY) ?? "{}")
    if (!value || typeof value !== "object" || Array.isArray(value)) return {}
    return Object.fromEntries(
      Object.entries(value).filter(
        ([, visit]) =>
          visit &&
          typeof visit.count === "number" &&
          Number.isFinite(visit.count) &&
          visit.count >= 0 &&
          typeof visit.last === "number" &&
          Number.isFinite(visit.last)
      )
    )
  } catch {
    return {}
  }
}

export function recordVisit(storage: Storage, id: string, now = Date.now()) {
  const visits = readVisits(storage)
  const previous = Object.hasOwn(visits, id) ? (visits[id]?.count ?? 0) : 0
  visits[id] = { count: previous + 1, last: now }
  const bounded = Object.fromEntries(
    Object.entries(visits)
      .sort((a, b) => b[1].last - a[1].last)
      .slice(0, VISIT_LIMIT)
  )
  try {
    storage.setItem(VISITS_KEY, JSON.stringify(bounded))
  } catch {
    return
  }
}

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
      const recency = Number.isFinite(last) ? 8 / (1 + Math.max(0, now - last) / DAY_MS) : 0
      const frequency = Math.log2(1 + (visit?.count ?? 0))
      const exact = words.length && title === query.trim().toLowerCase() ? 30 : 0
      return { row, index, score: exact + recency + frequency }
    })
    .filter((row) => row !== null)
    .sort((a, b) => b.score - a.score || a.index - b.index)
    .map((result) => result.row)
}
