import { expect, test, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { PHONE_LAYOUT_PX } from "../src/lib/breakpoints"
import { SIDEBAR_RAIL_PX } from "../src/lib/layout"
import { APP_MENU } from "../src/lib/menu-labels"
import { expectSessionsTab, showProjectsTab, startSession } from "./actions"
import { appAction } from "./menus"

const exec = promisify(execFile)
const WIDTH_SLACK_PX = 1
const BANNER_LINE_PX = 34
const EDGE_SLACK_PX = 1
const SCOPE_ACTIONS = ["scope-graph", "scope-overview"]

async function expectScopeActions(scope: Locator | Page) {
  for (const id of SCOPE_ACTIONS) await expect(scope.getByTestId(id)).toBeVisible()
}

/** Signs in, returning the project the server runs in. */
async function signIn(page: Page): Promise<string> {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  return runtime.project
}

test("no screen has a top bar: a phone's tab bar ends in a menu of the page's buttons, and a wide sidebar holds them and collapses to a rail", async ({ page }, info) => {
  await signIn(page)
  await expect(page.getByRole("banner")).toHaveCount(0)
  if (page.viewportSize()!.width < PHONE_LAYOUT_PX) {
    await expect(page.getByRole("tablist", { name: "Open tabs", exact: true }).locator("..").getByRole("button", { name: APP_MENU, exact: true })).toBeVisible()
    await page.getByTestId("drawer-toggle").filter({ visible: true }).click()
    const drawer = page.getByRole("dialog")
    await expectSessionsTab(drawer)
    await expect(drawer.getByTestId("scope-projects")).toHaveCount(1)
    await expectScopeActions(drawer)
    await expect(drawer.getByTestId("scope-graph")).toHaveText("Graph")
    const tree = await showProjectsTab(drawer)
    await expect(drawer.getByTestId("session-search")).toHaveCount(1)
    await expectScopeActions(drawer)
    await tree.getByTestId("all-projects").click()
    await expect(drawer).toHaveCount(1)
    await expectSessionsTab(drawer)
    await expectScopeActions(drawer)
    await page.keyboard.press("Escape")
    await expect(drawer).toHaveCount(0)
    await appAction(page, "New session")
    await expect(page.getByRole("heading", { name: "New session", exact: true })).toBeVisible()
    await expect(page.getByTestId("new-session-flow").filter({ visible: true })).toBeVisible()
    return
  }
  const brand = page.getByRole("heading", { name: "Caudra", exact: true })
  await expect(brand.locator("img")).toBeVisible()
  const sidebar = page.locator("#sidebar[data-panel]")
  const width = async () => (await sidebar.boundingBox())!.width
  const toggle = page.getByRole("button", { name: "Toggle Sidebar", exact: true })
  const search = page.getByTestId("session-search")
  const open = await width()
  await expectSessionsTab(page)
  await expectScopeActions(page)
  const tree = await showProjectsTab(page)
  await expect(search).toHaveCount(1)
  await expectScopeActions(page)
  await tree.getByTestId("all-projects").click()
  await expectSessionsTab(page)
  const place = await toggle.boundingBox()

  await toggle.click()
  await expect.poll(width).toBe(SIDEBAR_RAIL_PX)
  expect(await toggle.boundingBox()).toEqual(place)
  await expect(toggle).toBeFocused()
  await expect(search).toBeHidden()
  await expect(page.getByTestId("scope-projects")).toBeHidden()
  await expect(page.getByTestId("sidebar-projects")).toBeHidden()
  await expect(page.getByTestId("sidebar-sessions")).toBeHidden()
  await expect(page.getByTestId("scope-graph")).toHaveAccessibleName("Graph")
  await expect(brand).toHaveClass(/sr-only/)
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-rail.png`), animations: "disabled" })

  const buttons = page.getByTestId("sidebar-buttons")
  const searchAll = buttons.getByRole("button", { name: "Search everything", exact: true })
  await searchAll.click()
  const palette = page.getByRole("dialog", { name: "Go to anything" })
  await palette.getByRole("combobox").fill(">Open Preferences")
  await palette.getByRole("option", { name: /Open Preferences/ }).click()
  await expect(page.getByRole("dialog", { name: "Preferences" })).toBeVisible()
  await page.keyboard.press("Escape")
  await expect(searchAll).toBeFocused()
  await buttons.getByRole("button", { name: "New session", exact: true }).click()
  await expect(page.getByRole("heading", { name: "New session", exact: true })).toBeVisible()
  await expect(page.getByTestId("new-session-flow").filter({ visible: true })).toBeVisible()
  await page.getByRole("button", { name: "Settings", exact: true }).click()
  await expect(page.getByRole("menuitem", { name: /^Manage/ })).toBeVisible()
  await page.keyboard.press("Escape")
  await expect(page.getByRole("menu")).toHaveCount(0)

  await page.getByTestId("scope").click()
  await expect.poll(async () => Math.abs((await width()) - open)).toBeLessThan(WIDTH_SLACK_PX)
  await expect(sidebar.getByTestId("sidebar-projects")).toHaveAttribute("aria-selected", "true")
  await expect(sidebar.getByTestId("scope-projects")).toBeVisible()
  await expect(search).toBeHidden()
  await expectScopeActions(sidebar)
  await expect(toggle).toBeFocused()
  await page.keyboard.press("Control+b")
  await expect.poll(width).toBe(SIDEBAR_RAIL_PX)
  await page.keyboard.press("Control+b")
  await expect.poll(async () => Math.abs((await width()) - open)).toBeLessThan(WIDTH_SLACK_PX)
  await sidebar.getByTestId("sidebar-sessions").click()
  await expectSessionsTab(sidebar)

  const edge = page.getByRole("separator", { name: "Resize sidebar" })
  await edge.focus()
  await edge.press("Enter")
  await expect.poll(width).toBe(SIDEBAR_RAIL_PX)
  await expect(search).toBeHidden()
  await edge.press("Enter")
  await expect.poll(async () => Math.abs((await width()) - open)).toBeLessThan(WIDTH_SLACK_PX)
  await expect(search).toBeVisible()

  const tabs = page.getByRole("region", { name: "Open tabs", exact: true })
  await tabs.getByRole("button", { name: "Open right panel", exact: true }).click()
  await expect(page.getByRole("region", { name: "Workspace panel", exact: true })).toBeVisible()
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-layout.png`), animations: "disabled" })
  await tabs.getByRole("button", { name: "Close right panel", exact: true }).click()
  await expect(page.getByRole("navigation", { name: "Right panel", exact: true })).toBeHidden()
})

test("an unreachable server says so above the workspace, on one line where the screen is wide", async ({ page }, info) => {
  await signIn(page)
  await page.route("**/api/**", (route) => route.abort())
  await page.reload()
  const banner = page.getByRole("alert").filter({ hasText: "The Caudra server is unreachable" })
  await expect(banner).toContainText("This page reconnects once the server runs again.")
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-unreachable.png`), animations: "disabled" })
  const box = (await banner.boundingBox())!
  expect(box.width).toBe(page.viewportSize()!.width)
  if (box.width >= PHONE_LAYOUT_PX) expect(box.height).toBeLessThanOrEqual(BANNER_LINE_PX)
})

test("a session's conversation starts right under its tab, and the tab rows beside it are level", async ({ page }) => {
  test.skip(page.viewportSize()!.width < PHONE_LAYOUT_PX, "a phone has no right panel")
  const project = await signIn(page)
  await startSession(page, project)
  const height = async (locator: Locator) => (await locator.boundingBox())!.height
  const tabBar = (await page.locator(".tab-bar").boundingBox())!
  const conversation = (await page.getByTestId("message-list").boundingBox())!
  expect(Math.abs(conversation.y - (tabBar.y + tabBar.height))).toBeLessThanOrEqual(EDGE_SLACK_PX)

  await page.getByRole("button", { name: "Open right panel", exact: true }).click()
  const panelTabs = page.getByRole("navigation", { name: "Right panel", exact: true })
  await expect(panelTabs).toBeVisible()
  expect(await height(panelTabs)).toBe(await height(page.getByTestId("main-tabs")))
})
