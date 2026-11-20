import type { Locator, Page } from "@playwright/test"

/** Chrome's shortest thumb. */
const MIN_THUMB = 20

export type Direction = "down" | "up"

type Scroller = { scrollTop: number; scrollHeight: number; clientHeight: number; bar: number }

/** The thumb's length and how far down its track it sits, past an arrow button as tall as the bar is wide. */
function thumbOf({ scrollTop, scrollHeight, clientHeight, bar }: Scroller) {
  const track = clientHeight - 2 * bar
  const length = Math.max(track * clientHeight / scrollHeight, MIN_THUMB)
  return { track, length, top: bar + (track - length) * scrollTop / (scrollHeight - clientHeight) }
}

/** Presses the middle of `scroller`'s thumb, which a test sees only once its browser draws scrollbars. */
export async function grabThumb(page: Page, scroller: Locator) {
  const shown = await scroller.evaluate((element: HTMLElement) => {
    const box = element.getBoundingClientRect()
    const { scrollTop, scrollHeight, clientHeight } = element
    return { scrollTop, scrollHeight, clientHeight, bar: element.offsetWidth - element.clientWidth, right: box.right, top: box.top + element.clientTop }
  })
  if (shown.bar <= 0) throw new Error("The browser draws no scrollbar to drag")
  const thumb = thumbOf(shown)
  const x = shown.right - shown.bar / 2
  const y = shown.top + thumb.top + thumb.length / 2
  await page.mouse.move(x, y)
  await page.mouse.down()
  return {
    /** Moves the thumb `travel` pixels from where it was pressed, down when positive. */
    move: (travel: number) => page.mouse.move(x, y + travel),
    release: () => page.mouse.up(),
  }
}

/** How far the content moves for `travel` pixels of the thumb, as Chrome maps a thumb onto its scroller. */
export function thumbStep(travel: number, scroller: Scroller) {
  const { track, length } = thumbOf(scroller)
  return travel * (scroller.scrollHeight - scroller.clientHeight) / (track - length)
}
