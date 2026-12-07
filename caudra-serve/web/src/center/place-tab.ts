/** Told on a tab's content after it moved in a way that reloaded every frame inside it. */
export const TAB_RELOADED = "caudra:tab-reloaded"

const placed = new WeakSet<HTMLElement>()

/** Puts a tab's content into its pane's slot. A browser that can move a connected node keeps the
 * frames inside alive; otherwise they reload, and `TAB_RELOADED` lets a frame that cannot load its
 * address twice start over. */
export function placeTab(slot: HTMLElement, content: HTMLElement) {
  const moving = placed.has(content)
  placed.add(content)
  if (moving && content.isConnected && slot.isConnected && typeof slot.moveBefore === "function") {
    try {
      slot.moveBefore(content, null)
      return
    } catch {}
  }
  slot.appendChild(content)
  if (moving) content.dispatchEvent(new Event(TAB_RELOADED, { bubbles: true }))
}
