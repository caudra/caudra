const SCROLLING = new Set(["auto", "scroll"])

/** The nearest ancestor of `element` that scrolls it up and down, such as a
 * dialog taller than the screen, or null where only the viewport does. A box
 * that scrolls only sideways, such as a wide table's, holds all its height in
 * view and is passed over. */
export function scrollerOf(element: Element): HTMLElement | null {
  for (let parent = element.parentElement; parent; parent = parent.parentElement) {
    if (SCROLLING.has(getComputedStyle(parent).overflowY) && parent.scrollHeight > parent.clientHeight) return parent
  }
  return null
}
