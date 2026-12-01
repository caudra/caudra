import { expect, type Locator, type Page } from "@playwright/test"

import { ALL_TABS, TAB_SWITCHER } from "../src/lib/menu-labels"

const NEW_TAB = "New tab"
const TAB_ACTIONS = "Tab actions"
const OPEN_TABS = "Open tabs"

const switcherOf = (page: Page) => page.getByTestId(TAB_SWITCHER).filter({ visible: true })
/** The list of every tab, found while a menu over it hides it from assistive technology, so a wait for it to close holds until it leaves the page. */
const listOf = (page: Page) => page.getByRole("dialog", { name: ALL_TABS, exact: true, includeHidden: true })

/** The tab a bar below 1024 px shows, leaving out the Home button beside it. */
export const barTabs = (page: Page) => page.getByRole("tablist", { name: OPEN_TABS, exact: true }).locator('[role="tab"]:not([data-testid="home-tab"])')

/** Whether the tab bar shows one tab and a count that opens the list of every tab, as below 1024 px. */
async function listsTabs(page: Page): Promise<boolean> {
  return await switcherOf(page).count() > 0
}

/** Where a tab can be chosen: the tab bar within `bar`, or below 1024 px the
 * list of every tab, which this opens. */
export async function tabsOf(page: Page, bar: Page | Locator = page): Promise<Page | Locator> {
  if (!await listsTabs(page)) return bar
  await switcherOf(page).click()
  const list = listOf(page)
  await expect(list).toBeVisible()
  return list
}

/** Shows the tab `find` locates within a scope, as a click on it in the tab bar
 * does, and on a phone through the list of every tab. */
export async function chooseTab(page: Page, find: (scope: Page | Locator) => Locator, bar: Page | Locator = page) {
  await find(await tabsOf(page, bar)).click()
  await expect(listOf(page)).toHaveCount(0)
}

/** Closes the list of every tab where one is open, without choosing a tab. */
export async function closeTabList(page: Page) {
  const list = listOf(page)
  if (await list.count() === 0) return
  await page.keyboard.press("Escape")
  await expect(list).toHaveCount(0)
}

/** Expects `find` to match `count` tabs, which a phone counts in the list of every tab. */
export async function expectTabCount(page: Page, find: (scope: Page | Locator) => Locator, count: number) {
  await expect(find(await tabsOf(page))).toHaveCount(count)
  await closeTabList(page)
}

/** The `data-path`s of the tabs `selector` matches, in order, which a phone reads from the list of every tab. */
export async function tabPaths(page: Page, selector: string): Promise<(string | null)[]> {
  const paths = await (await tabsOf(page)).locator(selector).evaluateAll((tabs) => tabs.map((tab) => tab.getAttribute("data-path")))
  await closeTabList(page)
  return paths
}

/** Opens the New tab menu: the tab bar's plus button, or below 1024 px the one atop the list of every tab. */
export async function openNewTabMenu(page: Page) {
  await (await tabsOf(page)).getByRole("button", { name: NEW_TAB, exact: true }).filter({ visible: true }).first().click()
}

/** Opens a new tab with the New tab menu's item `testId`, tapped where `touch`, and waits for the list of every tab to close. */
export async function openNewTab(page: Page, testId: string, touch = false) {
  await openNewTabMenu(page)
  const item = page.getByTestId(testId)
  await (touch ? item.tap() : item.click())
  await expect(listOf(page)).toHaveCount(0)
}

/** Opens the shown tab's actions: the bar's Tab actions menu within `scope`, or
 * below 1024 px the context menu of the one tab the bar shows. */
export async function openTabActions(page: Page, scope: Page | Locator = page) {
  if (await listsTabs(page)) await barTabs(page).click({ button: "right" })
  else await scope.getByRole("button", { name: TAB_ACTIONS, exact: true }).click()
}
