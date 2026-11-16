import { expect, type Page } from "@playwright/test"

import { APP_MENU, SESSION_MENU } from "../src/lib/menu-labels"

/** Clicks the page's button `name`, which a phone keeps in its menu at the end of the tab bar. */
export async function appAction(page: Page, name: string) {
  const menu = page.getByRole("button", { name: APP_MENU, exact: true }).filter({ visible: true })
  const button = page.getByRole("button", { name, exact: true }).filter({ visible: true })
  await expect(menu.or(button).first()).toBeVisible()
  if (await menu.count() === 0) return button.click()
  await menu.click()
  await page.getByRole("menuitem", { name, exact: true }).click()
}

/** Clicks the chat header's button `testId`, which a phone keeps in the session menu. */
export async function chatHeaderAction(page: Page, testId: string, phone: boolean) {
  if (phone) await page.getByRole("button", { name: SESSION_MENU, exact: true }).filter({ visible: true }).click()
  await page.getByTestId(testId).filter({ visible: true }).click()
}
