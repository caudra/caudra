import { createContext } from "react"

import type { ListedSession } from "@/sessions/api"

/** The rows picked to change together. */
export interface Selection {
  selected: ReadonlySet<string>
  /** The rows picked, in the order the list shows them. */
  chosen: ListedSession[]
  /** Adds or drops `id`, or with `range` adds every row from the last pick to it. */
  pick: (id: string, range: boolean) => void
  clear: () => void
}

/** Null where rows cannot be picked together, as among the archived. */
export const SelectionContext = createContext<Selection | null>(null)

export function selectedLabel(count: number): string {
  return `${count} selected`
}

/** `selected` after a pick of `id` among the rows in `order`. A range runs
 * from `anchor`, the last row picked alone. */
export function picked(
  selected: ReadonlySet<string>,
  order: string[],
  id: string,
  anchor: string | null
): ReadonlySet<string> {
  const next = new Set(selected)
  const from = anchor === null ? -1 : order.indexOf(anchor)
  if (from < 0) {
    if (!next.delete(id)) next.add(id)
    return next
  }
  const to = order.indexOf(id)
  for (const between of order.slice(Math.min(from, to), Math.max(from, to) + 1)) next.add(between)
  return next
}
