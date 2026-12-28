import { expect, type Locator, type Page } from "@playwright/test"

import { APP_MENU, SESSION_MENU } from "../src/lib/menu-labels"
import { PHONE_LAYOUT_PX } from "../src/lib/breakpoints"

const EDGE_INSET = 4
const SEARCH = "Search everything"
const INTERACTIVE = "a, button, input, textarea, select, [role=button], [tabindex]:not([tabindex='-1'])"

/** Clicks the page's button `name`, which a phone keeps in its menu at the end of the tab bar. */
export async function appAction(page: Page, name: string) {
  const menu = page.getByRole("button", { name: APP_MENU, exact: true }).filter({ visible: true })
  const button = page.getByRole("button", { name, exact: true }).filter({ visible: true })
  await expect(menu.or(button).first()).toBeVisible()
  if (await menu.count() === 0) return button.click()
  await menu.click()
  await page.getByRole("menuitem", { name, exact: true }).click()
}

/** Runs `action` from the search over everything. */
export async function paletteAction(page: Page, action: string) {
  await appAction(page, SEARCH)
  const search = page.getByRole("combobox", { name: SEARCH })
  await search.fill(`>${action}`)
  await page.getByRole("option", { name: action, exact: true }).click()
  await expect(search).not.toBeVisible()
}

/** Clicks the chat's button `testId` at the end of its status strip, which a phone keeps in the session menu. */
export async function chatAction(page: Page, testId: string, phone: boolean) {
  if (phone) await page.getByRole("button", { name: SESSION_MENU, exact: true }).filter({ visible: true }).click()
  await page.getByTestId(testId).filter({ visible: true }).click()
}

/** Clicks the selection bar's action `testId` on the Computers page, which a phone keeps in the bar's menu, and waits
 * for that menu to close, since its trigger takes no click until then. */
export async function selectionAction(page: Page, testId: string) {
  const bar = page.getByTestId("computers-bulk-bar")
  if (page.viewportSize()!.width >= PHONE_LAYOUT_PX) return bar.getByTestId(testId).click()
  await bar.getByTestId("computers-bulk-more").click()
  await page.getByRole("menuitem").and(page.getByTestId(testId)).click()
  await expect(page.getByRole("menu")).toHaveCount(0)
}

/** Runs `check` on the chat's machine chip, which a phone keeps in the Session menu, whose button
 * stays whole on screen however long the machine's name. */
export async function checkMachineChip(page: Page, check: (chip: Locator) => Promise<void>) {
  const phone = page.viewportSize()!.width < PHONE_LAYOUT_PX
  const sessionMenu = page.getByRole("button", { name: SESSION_MENU, exact: true }).filter({ visible: true })
  await expect(sessionMenu).toBeInViewport({ ratio: 1 })
  if (phone) await sessionMenu.click()
  await check(page.getByTestId("node-chip").filter({ visible: true }).first())
  if (phone) {
    await page.keyboard.press("Escape")
    await expect(page.getByRole("menu")).toHaveCount(0)
  }
}

/** Clicks the bare conversation beside `panel` and expects the click to close it. */
export async function clickOutside(page: Page, panel: Locator) {
  const list = page.getByRole("log", { name: "Conversation", exact: true }).filter({ visible: true })
  const box = (await list.boundingBox())!
  const covered = (await panel.boundingBox())!
  const y = box.y + EDGE_INSET
  const coversCorner = covered.x <= box.x + EDGE_INSET && covered.y <= y && y <= covered.y + covered.height
  const x = coversCorner ? covered.x + covered.width + EDGE_INSET : box.x + EDGE_INSET
  const bare = await list.evaluate((element, { x, y, interactive }) => {
    const hit = document.elementFromPoint(x, y)
    const control = hit?.closest(interactive)
    return hit != null && element.contains(hit) && (control == null || control.contains(element))
  }, { x, y, interactive: INTERACTIVE })
  expect(bare, `the point ${x},${y} is bare conversation`).toBe(true)
  await page.mouse.click(x, y)
  await expect(panel).toHaveCount(0)
}
