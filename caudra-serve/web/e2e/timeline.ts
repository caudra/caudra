import { expect, type Locator, type Page } from "@playwright/test"

/** Scrolls the timeline toward its start until `row` is drawn: it draws only
 * the rows near its view. The wheel lets go of the end first, as a reader's would. */
export async function revealEarlier(page: Page, row: Locator) {
  const list = page.getByTestId("message-list")
  await expect(async () => {
    if ((await row.count()) === 0)
      await list.evaluate((scroller) => {
        scroller.dispatchEvent(new WheelEvent("wheel", { deltaY: -1, bubbles: true }))
        scroller.scrollBy(0, -scroller.clientHeight)
      })
    await expect(row.first()).toBeAttached({ timeout: 1_000 })
  }).toPass()
}

/** The text of each of `rows`, in the order the timeline shows them. Rows sit
 * in the document in the order they were drawn until the list sorts them. */
export function textsInOrder(rows: Locator): Promise<string[]> {
  return rows.evaluateAll((elements) =>
    elements
      .map((element) => ({
        at: Number(element.closest<HTMLElement>("[data-row-index]")?.dataset.rowIndex),
        text: element.textContent ?? ""
      }))
      .sort((one, other) => one.at - other.at)
      .map(({ text }) => text)
  )
}

/** The menu of the latest turn drawn: the footer on the row furthest down. */
export async function lastTurnMenu(page: Page): Promise<Locator> {
  const footers = page.getByTestId("turn-usage")
  await expect(footers.first()).toBeAttached()
  const index = await footers.evaluateAll((elements) =>
    Math.max(...elements.map((element) => Number(element.closest<HTMLElement>("[data-row-index]")?.dataset.rowIndex)))
  )
  return page.locator(`[data-row-index="${index}"]`).getByTestId("turn-usage").getByRole("button")
}

/** Takes the timeline back to its end if the reader let go of it. */
export async function backToLatest(page: Page) {
  if ((await page.getByTestId("timeline").getAttribute("data-follow")) === "released")
    await page.getByRole("button", { name: /^Jump to latest/ }).click()
}
