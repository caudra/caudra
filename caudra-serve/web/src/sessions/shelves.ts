import { useState } from "react"

export const SHELF_KEY = "caudra-sidebar-shelf-"
export const SHELF_OPEN = "open"
export const SHELF_CLOSED = "closed"
export const RECENT_SHELF = "recent"

/** Whether the shelf `name` is open, which is `openAtFirst` until the user folds or opens it, and what does that. */
export function useShelf(name: string, openAtFirst = true): [open: boolean, toggle: () => void] {
  const key = `${SHELF_KEY}${name}`
  const [chosen, setChosen] = useState(() => localStorage.getItem(key))
  const open = chosen === null ? openAtFirst : chosen === SHELF_OPEN
  const toggle = () => {
    const next = open ? SHELF_CLOSED : SHELF_OPEN
    localStorage.setItem(key, next)
    setChosen(next)
  }
  return [open, toggle]
}
