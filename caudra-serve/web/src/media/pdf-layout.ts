/** The least height of the pages' view that fits about three thumbnails, from which the strip
 * opens on its own. */
export const AUTO_THUMBNAILS_HEIGHT = 480
/** The least width of the room the strip and the pages share from which the strip opens on its
 * own, so the pages keep most of it. */
export const AUTO_THUMBNAILS_WIDTH = 640
export const THUMBNAIL_CHOICES = ["auto", "open", "closed"] as const
/** Whether the thumbnail strip shows: as the viewer's height and the PDF's pages call for, until
 * this browser opens or closes it. */
export type ThumbnailChoice = (typeof THUMBNAIL_CHOICES)[number]

/** Where the view's top edge sits: within the page at `index`, `fraction` of its height down. */
export type Anchor = { index: number; fraction: number }

/** The pages of a scroller, in order: how many, and where each one's top and bottom sit. */
export type Pages = { count: number; top: (index: number) => number; bottom: (index: number) => number }

/** The first page whose bottom lies below `at`, or the last page. */
function pageAt(pages: Pages, at: number): number {
  let low = 0
  let high = pages.count - 1
  while (low < high) {
    const middle = (low + high) >> 1
    if (pages.bottom(middle) > at) high = middle
    else low = middle + 1
  }
  return low
}

/** The page that fills most of the view from `top` to `bottom`, the earlier on a tie. */
export function mostShown(pages: Pages, top: number, bottom: number): number {
  let best = pageAt(pages, top)
  let shown = 0
  for (let index = best; index < pages.count && pages.top(index) < bottom; index++) {
    const visible = Math.min(bottom, pages.bottom(index)) - Math.max(top, pages.top(index))
    if (visible > shown) {
      best = index
      shown = visible
    }
  }
  return best
}

/** Where `at` sits among `pages`. */
export function anchorAt(pages: Pages, at: number): Anchor {
  const index = pageAt(pages, at)
  const top = pages.top(index)
  return { index, fraction: (at - top) / Math.max(1, pages.bottom(index) - top) }
}

/** The scroll position that puts `anchor` back at the view's top edge. */
export function anchoredAt(pages: Pages, { index, fraction }: Anchor): number {
  const page = Math.min(index, pages.count - 1)
  const top = pages.top(page)
  return top + fraction * (pages.bottom(page) - top)
}

/** Scrolls `scroller`, and nothing around it, until `element` shows in it: `margin` below its top
 * edge when `margin` is given, else by as little as it takes. An element in view stays put. */
export function reveal(scroller: HTMLElement, element: Element, margin?: number) {
  const box = element.getBoundingClientRect()
  const view = scroller.getBoundingClientRect()
  const top = view.top + scroller.clientTop
  const left = view.left + scroller.clientLeft
  if (box.left < left || box.right > left + scroller.clientWidth) scroller.scrollLeft += box.left - left - (margin ?? 0)
  if (box.top >= top && box.bottom <= top + scroller.clientHeight) return
  scroller.scrollTop += margin !== undefined || box.top < top ? box.top - top - (margin ?? 0) : box.bottom - top - scroller.clientHeight
}

/** Whether the thumbnail strip shows under `choice`, for a PDF of `pages` pages in a `room` the
 * strip shares with the pages. */
export function showsThumbnails(choice: ThumbnailChoice, pages: number, room: { width: number; height: number }): boolean {
  if (choice !== "auto") return choice === "open"
  return pages > 1 && room.height >= AUTO_THUMBNAILS_HEIGHT && room.width >= AUTO_THUMBNAILS_WIDTH
}
