import { expect, test } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { PHONE_LAYOUT_PX } from "../src/lib/breakpoints"
import { SIDEBAR_RAIL_PX } from "../src/lib/layout"

const exec = promisify(execFile)
const WIDTH_SLACK_PX = 1

test("a wide screen has no top bar: the sidebar holds the page's buttons and collapses to a rail of them", async ({ page }, info) => {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  const brand = page.getByRole("heading", { name: "Caudra", exact: true })
  await expect(brand.locator("img")).toBeVisible()
  if (page.viewportSize()!.width < PHONE_LAYOUT_PX) {
    await expect(page.getByRole("banner")).toContainText("Caudra")
    return
  }
  await expect(page.getByRole("banner")).toHaveCount(0)
  const sidebar = page.locator("#sidebar[data-panel]")
  const width = async () => (await sidebar.boundingBox())!.width
  const toggle = page.getByRole("button", { name: "Toggle Sidebar", exact: true })
  const search = page.getByTestId("session-search")
  const open = await width()
  const place = await toggle.boundingBox()

  await toggle.click()
  await expect.poll(width).toBe(SIDEBAR_RAIL_PX)
  expect(await toggle.boundingBox()).toEqual(place)
  await expect(toggle).toBeFocused()
  await expect(search).toBeHidden()
  await expect(brand).toHaveClass(/sr-only/)
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-rail.png`), animations: "disabled" })

  const buttons = page.getByTestId("sidebar-buttons")
  await buttons.getByRole("button", { name: "Search everything", exact: true }).click()
  await expect(page.getByRole("dialog", { name: "Go to anything" })).toBeVisible()
  await page.keyboard.press("Escape")
  await buttons.getByRole("button", { name: "New session", exact: true }).click()
  await expect(page.getByRole("dialog", { name: "New session", exact: true })).toBeVisible()
  await page.keyboard.press("Escape")
  await page.getByRole("button", { name: "Settings", exact: true }).click()
  await expect(page.getByRole("menuitem", { name: /^Devices/ })).toBeVisible()
  await page.keyboard.press("Escape")
  await expect(page.getByRole("menu")).toHaveCount(0)

  await toggle.focus()
  await page.keyboard.press("Control+b")
  await expect.poll(async () => Math.abs((await width()) - open)).toBeLessThan(WIDTH_SLACK_PX)
  await expect(search).toBeVisible()

  const edge = page.getByRole("separator", { name: "Resize sidebar" })
  await edge.focus()
  await edge.press("Enter")
  await expect.poll(width).toBe(SIDEBAR_RAIL_PX)
  await expect(search).toBeHidden()
  await edge.press("Enter")
  await expect.poll(async () => Math.abs((await width()) - open)).toBeLessThan(WIDTH_SLACK_PX)
  await expect(search).toBeVisible()

  const tabs = page.getByRole("region", { name: "Tabs", exact: true })
  await tabs.getByRole("button", { name: "Open right panel", exact: true }).click()
  await expect(page.getByRole("region", { name: "Workspace panel", exact: true })).toBeVisible()
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-layout.png`), animations: "disabled" })
  await tabs.getByRole("button", { name: "Close right panel", exact: true }).click()
  await expect(page.getByRole("navigation", { name: "Right panel", exact: true })).toBeHidden()
})
