import { expect, type Page } from "@playwright/test"

import { PHONE_LAYOUT_PX } from "../src/lib/breakpoints"

const SETTINGS = "Settings"
const sidebarSheet = (page: Page) => page.getByRole("dialog", { name: "Sidebar", exact: true })

/** Opens the settings menu. A phone keeps it in the sidebar, which this opens first. */
export async function openSettings(page: Page) {
  const phone = page.viewportSize()!.width < PHONE_LAYOUT_PX
  if (phone && !(await sidebarSheet(page).isVisible())) await page.getByRole("button", { name: "Toggle Sidebar", exact: true }).click()
  await page.getByRole("button", { name: SETTINGS, exact: true }).click()
  await expect(page.getByRole("menu", { name: SETTINGS, exact: true })).toBeVisible()
}

/** Closes the sidebar a phone opened to reach the settings. */
export async function hideSidebarSheet(page: Page) {
  if (await sidebarSheet(page).isVisible()) await page.keyboard.press("Escape")
  await expect(sidebarSheet(page)).not.toBeVisible()
}

export async function chooseTheme(page: Page, theme: "Light" | "Dark" | "System") {
  await openSettings(page)
  await page.getByRole("menuitemradio", { name: theme, exact: true }).click()
  await expect(page.getByRole("menu", { name: SETTINGS, exact: true })).not.toBeVisible()
  await hideSidebarSheet(page)
}
