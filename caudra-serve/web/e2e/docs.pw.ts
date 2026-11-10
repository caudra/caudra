import { expect, test } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

const exec = promisify(execFile)
const SECTION = "Web server › Devices"
const LINKED = "https://caudra.ai/docs/configuration/#directory-layout"
const READ_ON = "terminals"
const READ_ON_TITLE = "Terminals"

test("the palette finds a docs section, the reader follows a docs link, Back returns, and the panel reopens where reading left off", async ({ page }) => {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  const place = () => ["panel", "doc", "section"].map((key) => new URL(page.url()).searchParams.get(key))
  if (!await page.getByTestId("cwd").isVisible()) await page.getByText("Advanced directory", { exact: true }).click()
  await page.getByTestId("cwd").fill(runtime.project)
  await page.getByTestId("new-session").click()
  await expect(page.getByTestId("prompt")).toBeVisible()

  await page.getByRole("button", { name: "Search everything", exact: true }).click()
  await page.getByRole("combobox", { name: "Search everything" }).fill("devices")
  await page.getByRole("group", { name: "Docs", exact: true }).getByRole("option", { name: SECTION }).click()
  const reader = page.getByTestId("docs-reader")
  await expect(reader.getByRole("heading", { name: "Devices", exact: true })).toBeInViewport()
  await expect.poll(place).toEqual(["docs", "serve", "devices"])

  await reader.locator(`[data-docs-anchor="devices"] a[href="${LINKED}"]`).click()
  await expect(reader.getByRole("heading", { name: "Directory layout", exact: true })).toBeInViewport()
  await expect.poll(place).toEqual(["docs", "configuration", "directory-layout"])

  await page.getByRole("button", { name: "Back", exact: true }).click()
  await expect(reader.getByRole("heading", { name: "Devices", exact: true })).toBeInViewport()
  await expect.poll(place).toEqual(["docs", "serve", "devices"])

  await reader.locator(`[data-docs-anchor="${READ_ON}"]`).evaluate((section) => section.scrollIntoView({ block: "start" }))
  await expect.poll(place).toEqual(["docs", "serve", READ_ON])
  await expect(page.getByTestId("docs-place")).toHaveText(`Web server › ${READ_ON_TITLE}`)
  await page.getByRole("button", { name: "Close panel", exact: true }).click()
  await expect(reader).toHaveCount(0)
  await page.keyboard.press("Control+/")
  await expect(reader.getByRole("heading", { name: READ_ON_TITLE, exact: true })).toBeInViewport()
  await expect.poll(place).toEqual(["docs", "serve", READ_ON])
})
