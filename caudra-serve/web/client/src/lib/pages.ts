import { useState } from "react"

/** How many rows a long list shows at once. */
export const PAGE_SIZE = 50

export interface Page<T> {
  rows: readonly T[]
  /** The page shown, from 0, which is never past the last. */
  page: number
  pages: number
}

/** The rows of page `page` of `rows`, `size` to a page. */
export function pageOf<T>(rows: readonly T[], page: number, size = PAGE_SIZE): Page<T> {
  const pages = Math.max(1, Math.ceil(rows.length / size))
  const shown = Math.min(Math.max(page, 0), pages - 1)
  return { rows: rows.slice(shown * size, (shown + 1) * size), page: shown, pages }
}

/** The page a list shows, back to the first each time `key`, such as its search, changes. */
export function usePage(key: unknown): [number, (page: number) => void] {
  const [held, setHeld] = useState({ key, page: 0 })
  return [Object.is(held.key, key) ? held.page : 0, (page) => setHeld({ key, page })]
}
