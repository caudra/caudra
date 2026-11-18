import { useState } from "react"

import { clipText } from "@/chat/budget"

const SHOW_MORE = "Show more"

/** What the button offering the next page says: how many lines are left,
 * past how many it stopped counting, or, once the page is past that, nothing
 * more. Null when nothing was cut. */
export function moreLabel(hidden: number, uncounted: boolean): string | null {
  if (hidden === 0 && !uncounted) return null
  const left = !uncounted ? ` (${hidden} more ${hidden === 1 ? "line" : "lines"})` : hidden > 0 ? ` (more than ${hidden} lines)` : ""
  return `${SHOW_MORE}${left}`
}

/** `text` a page at a time: what shows, the label of the way to the next
 * page, or null at the end, and that way. */
export function useClippedText(text: string): { shown: string; more: string | null; showMore: () => void } {
  const [pages, setPages] = useState(1)
  const { shown, hidden, uncounted } = clipText(text, pages)
  return { shown, more: moreLabel(hidden, uncounted), showMore: () => setPages(pages + 1) }
}
