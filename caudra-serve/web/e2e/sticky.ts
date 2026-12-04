import { expect, type Locator, type Page } from "@playwright/test"

/** How far below its scroll area's top edge `hide` puts a control: well inside the sticky headers there. */
const UNDER_HEADERS_PX = 8

/** Whether a sticky header that does not hold `target` covers part of it. */
const covered = (target: Locator) =>
  target.evaluate((element) => {
    const shown = element.getBoundingClientRect()
    return [...document.querySelectorAll('[data-slot="sticky"]')].some((header) => {
      const edge = header.getBoundingClientRect()
      return !header.contains(element) && edge.bottom > shown.top && edge.top < shown.bottom
    })
  })

/** Scrolls `target`'s scroll area until `target` sits under its sticky headers. */
const hide = (target: Locator) =>
  target.evaluate((element, below) => {
    let area = element.parentElement
    while (area !== null && !/auto|scroll/.test(getComputedStyle(area).overflowY)) area = area.parentElement
    const scroller = area ?? document.scrollingElement!
    scroller.scrollTop += element.getBoundingClientRect().top - (area?.getBoundingClientRect().top ?? 0) - below
  }, UNDER_HEADERS_PX)

/** Focuses the control after `target`, hides `target` under the sticky headers, and steps back to it with Shift+Tab,
 * which must bring it out from under them. */
export async function stepBackUnderHeaders(page: Page, target: Locator) {
  await target.evaluate((element: HTMLElement) => element.focus({ preventScroll: true }))
  await page.keyboard.press("Tab")
  await hide(target)
  expect(await covered(target)).toBe(true)

  await page.keyboard.press("Shift+Tab")

  await expect(target).toBeFocused()
  await expect.poll(() => covered(target)).toBe(false)
}
