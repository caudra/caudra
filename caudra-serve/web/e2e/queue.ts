import { expect, type Locator, type Page } from "@playwright/test"

import { finger } from "./finger"

/** How far from a row's middle a drag lets go: above it lands before the row,
 * below it after, and the dragged row covers the row's place either way. */
const OFF_MIDDLE_PX = 4
const DRAG_STEPS = 8
/** How far an open drop slot sits from its neighbours at most: the space between two sections. */
const SNUG_PX = 8
/** How far boxes may overlap or miss, for subpixel rounding. */
const SLACK_PX = 1

/** The rows on either side of a place in the tray: the text of the row above,
 * or the name of the section it opens, and of the row below, or null at the
 * section's end. */
export interface Neighbours {
  above: string | null
  below: string | null
}

/** The neighbours of the open drop slot once the rows have slid aside, or
 * null while no slot shows, a row overlaps it, or it sits apart from them. */
export function slotNeighbours(page: Page): Promise<Neighbours | null> {
  return page.evaluate(
    ([snug, slack]) => {
      const slot = document.querySelector('[data-testid="queue-drop-slot"]')
      if (!slot?.parentElement) return null
      const box = slot.getBoundingClientRect()
      const marks = [...slot.parentElement.querySelectorAll("[data-queue-row]:not([data-dragging]), [data-queue-section] > .queue-section-name")].map(
        (element) => ({ element, rect: element.getBoundingClientRect() })
      )
      if (marks.some(({ rect }) => rect.bottom > box.top + slack && rect.top < box.bottom - slack)) return null
      const above = marks.filter(({ rect }) => rect.bottom <= box.top + slack).sort((one, other) => other.rect.bottom - one.rect.bottom)[0]
      const below = marks.filter(({ rect }) => rect.top >= box.bottom - slack).sort((one, other) => one.rect.top - other.rect.top)[0]
      if (!above || box.top - above.rect.bottom > snug || (below && below.rect.top - box.bottom > snug)) return null
      const text = (row: Element) => row.querySelector('[data-testid="queue-row-text"]')?.textContent ?? null
      return {
        above: above.element.matches(".queue-section-name") ? above.element.closest("[data-queue-section]")!.getAttribute("aria-label") : text(above.element),
        below: below && !below.element.matches(".queue-section-name") ? text(below.element) : null,
      }
    },
    [SNUG_PX, SLACK_PX] as const
  )
}

/** Whether `one` and `other` share some height on screen. */
export async function overlapDown(one: Locator, other: Locator): Promise<boolean> {
  const [first, second] = [await one.boundingBox(), await other.boundingBox()]
  return first !== null && second !== null && first.y < second.y + second.height && second.y < first.y + first.height
}

/** The neighbours `row` has in its section. */
export function rowNeighbours(row: Locator): Promise<Neighbours> {
  return row.evaluate((element) => {
    const text = (row: Element | null) => row?.querySelector('[data-testid="queue-row-text"]')?.textContent ?? null
    const previous = element.previousElementSibling
    return {
      above: previous ? text(previous) : element.closest("[data-queue-section]")!.getAttribute("aria-label"),
      below: text(element.nextElementSibling),
    }
  })
}

/** The queue's rows, opening the tray from its count in the status line where
 * it is shut, or the queue sheet on a phone once any sheet still closing has gone. */
export async function trayRows(page: Page, phone: boolean): Promise<Locator> {
  if (!phone) {
    const summary = page.getByTestId("queue-summary")
    await expect(summary).toBeVisible()
    if ((await summary.getAttribute("aria-expanded")) !== "true") await summary.click()
    await expect(page.getByTestId("queue-tray")).toBeVisible()
    return page.getByTestId("owner-queued-prompt")
  }
  const sheet = page.getByRole("dialog", { name: /^Queue/ })
  const state = await sheet.evaluateAll((sheets) => sheets[0]?.getAttribute("data-state") ?? null)
  if (phone && state !== "open") {
    await expect(sheet).toHaveCount(0)
    await page.getByTestId("queue-summary").click()
    await expect(sheet).toHaveAttribute("data-state", "open")
    await sheet.evaluate((element) => Promise.all(element.getAnimations().map((animation) => animation.finished)).then(() => undefined))
  }
  return page.getByTestId("owner-queued-prompt")
}

/** Whether `element` is drawn above whatever overlaps its centre. Hit testing
 * skips an element that takes no pointer events, so this lets it take them
 * while it looks. */
export function shownOnTop(element: Locator): Promise<boolean> {
  return element.evaluate((shown: HTMLElement) => {
    const box = shown.getBoundingClientRect()
    const pointerEvents = shown.style.pointerEvents
    shown.style.pointerEvents = "auto"
    const hit = document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2)
    shown.style.pointerEvents = pointerEvents
    return hit !== null && shown.contains(hit)
  })
}

/** Whether `inner`'s box, with `room` around it, lies inside `outer`'s. */
export async function insideBox(inner: Locator, outer: Locator, room = 0): Promise<boolean> {
  const [box, bounds] = [await inner.boundingBox(), await outer.boundingBox()]
  return (
    box !== null &&
    bounds !== null &&
    box.y - room >= bounds.y - SLACK_PX &&
    box.y + box.height + room <= bounds.y + bounds.height + SLACK_PX &&
    box.x >= bounds.x - SLACK_PX &&
    box.x + box.width <= bounds.x + bounds.width + SLACK_PX
  )
}

/** Waits until nothing that holds `element`, such as a sheet sliding open, still moves it. */
function settled(element: Locator): Promise<void> {
  return element.evaluate((shown) =>
    Promise.all(
      document
        .getAnimations()
        .filter((animation) => {
          const target = (animation.effect as KeyframeEffect | null)?.target
          return target instanceof Element && target.contains(shown)
        })
        .map((animation) => animation.finished.catch(() => undefined))
    ).then(() => undefined)
  )
}

/** Drags `row` by its grip to just above or below the middle of `onto`, to land
 * `side` of it, with a mouse or after a long press with a finger, and runs `midway`
 * before letting go. `onto` is found once the drag began, as an empty lane only
 * shows then, and the row must stay under the pointer while the tray makes room. */
export async function dragRow(
  page: Page,
  phone: boolean,
  row: Locator,
  onto: Locator,
  midway: () => Promise<void>,
  side: "before" | "after" = "before"
) {
  const grip = row.locator(".queue-grip")
  await settled(row)
  const held = (await grip.boundingBox())!
  const from = [held.x + held.width / 2, held.y + held.height / 2] as const
  const touch = phone ? await finger(page) : null
  if (touch) await touch.hold(from)
  else {
    await page.mouse.move(...from)
    await page.mouse.down()
  }
  await expect(row).toHaveAttribute("data-dragging", "")
  await expect(row.locator("xpath=ancestor::*[@data-sorting]")).toHaveCount(1)
  await expect.poll(async () => Math.abs((await grip.boundingBox())!.y - held.y)).toBeLessThanOrEqual(SLACK_PX)
  const target = (await onto.boundingBox())!
  const to = target.y + target.height / 2 + (side === "before" ? -OFF_MIDDLE_PX : OFF_MIDDLE_PX)
  const path = Array.from({ length: DRAG_STEPS }, (_, step) => {
    const share = (step + 1) / DRAG_STEPS
    return [from[0], from[1] + (to - from[1]) * share] as const
  })
  if (touch) {
    await touch.move(...path)
    await midway()
    await touch.lift()
    await touch.detach()
    return
  }
  for (const point of path) await page.mouse.move(...point)
  await midway()
  await page.mouse.up()
}
