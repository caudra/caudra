import { expect, type Page } from "@playwright/test"

import { SESSION_OPTIONS } from "../src/composer/pickers"
import { PHONE_LAYOUT_PX } from "../src/lib/breakpoints"

const SETTINGS = "Settings"
export const PLAN_MODE = "Plan"
const sidebarSheet = (page: Page) => page.getByRole("dialog", { name: "Sidebar", exact: true })

/** Opens the settings menu. A phone keeps it in the sidebar, which this opens first. */
export async function openSettings(page: Page) {
  const phone = page.viewportSize()!.width < PHONE_LAYOUT_PX
  if (phone && !(await sidebarSheet(page).isVisible())) await page.getByRole("button", { name: "Toggle Sidebar", exact: true }).click()
  await page.getByRole("button", { name: SETTINGS, exact: true }).click()
  await expect(page.getByRole("menu", { name: SETTINGS, exact: true })).toBeVisible()
}

export async function openManage(page: Page) {
  await openSettings(page)
  await page.getByTestId("open-manage").click()
  await expect(page.getByRole("dialog", { name: "Manage", exact: true })).toBeVisible()
}

/** Opens a server page from the settings menu, then `next` from the server pages' navigation, and
 * answers the page's main landmark. */
export async function openServerPage(page: Page, item: "apps" | "devices" | "nodes" | "integrations" | "connect" | "push" | "server-settings" | "spaces", next?: "connect" | "devices") {
  if (item === "apps" || item === "push") {
    await openSettings(page)
    if (item === "push") await page.getByTestId("open-preferences").click()
  } else await openManage(page)
  await page.getByTestId(`open-${item}`).click()
  if (next) await page.getByTestId(`fleet-page-${next}`).click()
  return page.getByRole("main")
}

/** Closes the sidebar a phone opened to reach the settings. */
export async function hideSidebarSheet(page: Page) {
  if (await sidebarSheet(page).isVisible()) await page.keyboard.press("Escape")
  await expect(sidebarSheet(page)).not.toBeVisible()
}

export async function chooseTheme(page: Page, theme: "Light" | "Dark" | "System") {
  await openSettings(page)
  await page.getByTestId("open-preferences").click()
  const preferences = page.getByRole("dialog", { name: "Preferences", exact: true })
  await preferences.getByRole("radio", { name: theme, exact: true }).click()
  await page.keyboard.press("Escape")
  await expect(preferences).not.toBeVisible()
  await expect(page.getByRole("menu", { name: SETTINGS, exact: true })).not.toBeVisible()
  await hideSidebarSheet(page)
}

/** Switches the session to `mode` with the Mode picker in the composer's
 * Session options. An Escape with no list open would stop the session's work. */
export async function switchMode(page: Page, mode: string) {
  const picker = page.getByRole("group", { name: SESSION_OPTIONS, exact: true }).getByRole("combobox", { name: "Mode", exact: true })
  await picker.click()
  await page.getByRole("option", { name: mode, exact: true }).click()
  await expect(picker).toHaveText(mode)
  await expect(page.getByRole("listbox")).toHaveCount(0)
}
