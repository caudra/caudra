import type { ChangeKind } from "@/drawing/compare"

export const DRAWING_MODE_LABELS = { changes: "Changes", "2-up": "2-up", swipe: "Swipe", onion: "Onion skin" }
export const CHANGE_LABELS: Record<ChangeKind, string> = { changed: "Changed", added: "Added", removed: "Removed", reordered: "Reordered" }
export const NO_ELEMENT_CHANGES = "No elements changed."
export const SHOW_ALL = "Show all"
export const CHANGES_LIST = "Changed elements"
export const DRAWING_CHANGES = "Drawing changes"
export const backgroundChanged = (old: string, next: string) => `Canvas colour ${old} → ${next}`
export const notListed = (count: number) => `${count.toLocaleString("en-US")} more not listed.`
