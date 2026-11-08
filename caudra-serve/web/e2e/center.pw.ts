import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

const DRAG_STEPS = 8
const EDGE_INSET = 12
const SIZE_TOLERANCE = 2

async function signIn(page: Page) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  if (!await page.getByTestId("cwd").isVisible()) await page.getByText("Advanced directory", { exact: true }).click()
  await page.getByTestId("cwd").fill(runtime.project)
  await page.getByTestId("new-session").click()
  await expect(page.getByTestId("prompt")).toBeVisible()
}

test("a tab dragged to a pane's edge splits it, the split resizes and survives a reload, and the menu joins it back", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "dragging tabs needs a fine pointer")
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  await signIn(page)
  const panes = page.getByTestId("center-pane")
  await expect(panes).toHaveCount(1)
  await page.getByRole("button", { name: "New tab", exact: true }).click()
  await page.getByTestId("new-terminal").click()
  const terminalTab = page.getByTestId("terminal-tab")
  await expect(terminalTab).toHaveAttribute("aria-selected", "true")
  await expect(page.locator(".xterm-helper-textarea")).toBeFocused()

  const box = (await panes.boundingBox())!
  await terminalTab.hover()
  await page.mouse.down()
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2, { steps: DRAG_STEPS })
  await expect(page.getByTestId("pane-drop-target")).toBeVisible()
  await page.mouse.move(box.x + box.width - EDGE_INSET, box.y + box.height / 2, { steps: DRAG_STEPS })
  await page.mouse.up()
  await expect(panes).toHaveCount(2)
  const first = page.getByRole("region", { name: "Pane 1", exact: true })
  const second = page.getByRole("region", { name: "Pane 2", exact: true })
  await expect(first.getByRole("tab", { name: "Chat", exact: true })).toBeVisible()
  await expect(second.getByTestId("terminal-tab")).toBeVisible()
  await expect(page.getByTestId("terminal-screen")).toBeVisible()
  await expect(page.getByTestId("prompt")).toBeVisible()

  const before = (await first.boundingBox())!.width
  const separator = page.getByRole("separator", { name: "Resize pane", exact: true })
  await separator.focus()
  await separator.press("ArrowRight")
  await expect.poll(async () => (await first.boundingBox())!.width).toBeGreaterThan(before)
  const resized = (await first.boundingBox())!.width
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, "center-split.png"), animations: "disabled" })

  await page.reload()
  await expect(panes).toHaveCount(2)
  await expect(second.getByTestId("terminal-tab")).toBeVisible()
  await expect(page.getByTestId("terminal-screen")).toBeVisible()
  await expect.poll(async () => Math.abs((await first.boundingBox())!.width - resized)).toBeLessThan(SIZE_TOLERANCE)

  await second.getByRole("button", { name: "Tab actions", exact: true }).click()
  await page.getByRole("menuitem", { name: "Move to pane 1", exact: true }).click()
  await expect(panes).toHaveCount(1)
  await expect(terminalTab).toHaveAttribute("aria-selected", "true")
  await page.getByTestId("close-terminal").click()
  await expect(terminalTab).toHaveCount(0)
  await expect(page.getByRole("tab", { name: "Chat", exact: true })).toHaveAttribute("aria-selected", "true")
  expect(errors).toEqual([])
})
