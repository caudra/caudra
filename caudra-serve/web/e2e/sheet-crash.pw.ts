import { expect, test } from "@playwright/test"

import { NOT_OPENED, OPEN_ANYWAY, SAVED } from "../src/media/sheet-words"
import { inFiles, opened, SHEET, status, trap, WORKBOOK } from "./workbook"
import { workbook } from "./xlsx"

/** Playwright's Chromium headless shell ends the renderer on a wasm trap, as a renderer that runs
 * out of memory or is killed ends, where full Chromium raises the trap in the page. */
const HEADLESS_SHELL = "chromium-headless-shell"
const PHONE_READS = "a phone opens every workbook read-only"
const BOOK = "crashed.xlsx"

test.use({ browserName: "chromium", channel: HEADLESS_SHELL })

test("a renderer that ends in a call to its spreadsheet engine leaves the version it held waiting for Open anyway", async ({ page }, info) => {
  test.skip(info.project.name === "phone", PHONE_READS)
  await opened(page, "crashed", { [BOOK]: workbook(SHEET, [{ at: "A1", value: 1 }]) })
  const viewer = await inFiles(page, BOOK)
  await expect(status(viewer)).toHaveText(SAVED)

  const crashed = page.waitForEvent("crash")
  void trap(viewer, "setUserInput", [0, 1, 1, "7"]).catch(() => undefined)
  await crashed

  const reloaded = await page.context().newPage()
  await reloaded.goto(page.url())
  const held = reloaded.getByTestId("center-pane").getByTestId("sheet-viewer").filter({ visible: true })
  await expect(status(held)).toHaveText(NOT_OPENED)
  await expect(held.locator(WORKBOOK)).toHaveCount(0)
  await held.getByRole("button", { name: OPEN_ANYWAY, exact: true }).click()
  await expect(status(held)).toHaveText(SAVED)
})

test("a workbook another tab shows opens in a second tab", async ({ page }, info) => {
  test.skip(info.project.name === "phone", PHONE_READS)
  await opened(page, "shown", { [BOOK]: workbook(SHEET, [{ at: "A1", value: 1 }]) })
  await expect(status(await inFiles(page, BOOK))).toHaveText(SAVED)

  const second = await page.context().newPage()
  await second.goto(page.url())
  const viewer = second.getByTestId("center-pane").getByTestId("sheet-viewer").filter({ visible: true })
  await expect(status(viewer)).toHaveText(SAVED)
  await expect(viewer.locator(WORKBOOK)).toBeVisible()
})
