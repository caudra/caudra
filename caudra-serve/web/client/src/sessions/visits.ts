import type { TokenStorage } from "@/store/shell"

export const VISITS_KEY = "caudra.session-visits"
const VISIT_LIMIT = 200
const DAY_MS = 86_400_000
const RECENCY_WEIGHT = 8
export type Visits = Record<string, { count: number; last: number }>
type Storage = Pick<TokenStorage, "getItem" | "setItem">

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

/** How much a session opened at `last`, `count` times, counts at `now`: more
 * the more recent and the more often. */
export function visitScore(last: number, count: number, now: number): number {
  const recency = Number.isFinite(last) ? RECENCY_WEIGHT / (1 + Math.max(0, now - last) / DAY_MS) : 0
  return recency + Math.log2(1 + count)
}
