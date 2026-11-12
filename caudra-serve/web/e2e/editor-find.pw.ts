import { test, expect, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

const FILE = "find.ts"
const NEEDLE = "needle"
const REPLACEMENT = "pin"
const NEEDLE_LINES = [30, 120, 125]
const LINE_COUNT = 160
const TARGET_LINE = 120
const LINES = Array.from({ length: LINE_COUNT }, (_, index) => {
  const line = index + 1
  if (line === 1) return "function outer() {"
  if (line === LINE_COUNT) return "}"
  return `  const value_${line} = ${NEEDLE_LINES.includes(line) ? `"${NEEDLE}"` : line}`
})
const TOUCH_TARGET = 44
const PHONE_FONT_SIZE = "16px"
const exec = promisify(execFile)

type CspWindow = Window & { violations: string[] }

async function openEditor(page: Page, name: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, name)
  await mkdir(root, { recursive: true })
  await writeFile(join(root, FILE), `${LINES.join("\n")}\n`)
  await exec("git", ["init", "-b", name], { cwd: root, env: runtime.env })
  await page.addInitScript(() => {
    (window as unknown as CspWindow).violations = []
    document.addEventListener("securitypolicyviolation", event => (window as unknown as CspWindow).violations.push(`${event.violatedDirective} ${event.blockedURI}`))
  })
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  if (!await page.getByTestId("cwd").isVisible()) await page.getByText("Advanced directory", { exact: true }).click()
  await page.getByTestId("cwd").fill(root)
  await page.getByTestId("new-session").click()
  await expect(page.getByTestId("prompt")).toBeVisible()
  await page.waitForURL(/\/sessions\/[^/?]+/)
  await page.goto(`${new URL(page.url()).pathname}?file=${FILE}`)
  const editor = page.getByRole("textbox", { name: `Editor for ${FILE}`, exact: true })
  await expect(editor).toContainText("function outer")
  return editor
}

const box = async (locator: Locator) => (await locator.boundingBox())!

test("find steps through matches clear of the pinned lines, replaces them all, and goes to a line", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "the keys need a hardware keyboard")
  const editor = await openEditor(page, "editor-find")
  const surface = page.locator(".cm-editor", { has: editor })
  const panel = surface.locator(".cm-panel.cm-search")
  const search = panel.getByRole("textbox", { name: "Find", exact: true })
  const current = surface.locator(".cm-line", { has: page.locator(".cm-searchMatch-selected") })

  await editor.locator(".cm-line").first().click()
  await editor.press("Control+f")
  await expect(search).toBeFocused()
  const panelBox = await box(panel)
  expect(panelBox.y + panelBox.height).toBeLessThanOrEqual((await box(surface.locator(".cm-scroller"))).y + 1)
  expect(panelBox.x + panelBox.width).toBeLessThanOrEqual((await box(surface.locator(".cm-minimap"))).x + 1)

  await search.pressSequentially(NEEDLE)
  for (const line of NEEDLE_LINES) {
    await search.press("Enter")
    await expect(current).toHaveText(LINES[line - 1]!)
  }
  await search.press("F3")
  await expect(current).toHaveText(LINES[NEEDLE_LINES[0]! - 1]!)
  await search.press("Shift+F3")
  await expect(current).toHaveText(LINES[NEEDLE_LINES[2]! - 1]!)
  await search.press("Shift+Enter")
  await expect(current).toHaveText(LINES[NEEDLE_LINES[1]! - 1]!)
  await search.press("Shift+Enter")
  await expect(current).toHaveText(LINES[NEEDLE_LINES[0]! - 1]!)
  const pinned = surface.locator(".cm-sticky-band")
  await expect(pinned).toContainText("function outer")
  expect((await box(current)).y).toBeGreaterThanOrEqual((await box(pinned)).y + (await box(pinned)).height - 1)

  await panel.getByRole("textbox", { name: "Replace", exact: true }).pressSequentially(REPLACEMENT)
  await panel.getByRole("button", { name: "Replace all", exact: true }).click()
  await expect(surface.locator(".cm-searchMatch")).toHaveCount(0)
  await expect(current).toHaveCount(0)
  await expect(editor).toContainText(`"${REPLACEMENT}"`)
  await search.press("Escape")
  await expect(panel).toHaveCount(0)
  await expect(editor).toBeFocused()

  const target = LINES[TARGET_LINE - 1]!.replace(NEEDLE, REPLACEMENT)
  await editor.press("Control+g")
  const goTo = surface.locator(".cm-panel.cm-goto-line").getByRole("textbox")
  await expect(goTo).toBeFocused()
  await goTo.fill(`${TARGET_LINE}:${target.indexOf(REPLACEMENT) + 1}`)
  await goTo.press("Enter")
  await expect(surface.locator(".cm-goto-line")).toHaveCount(0)
  await expect(editor.locator(".cm-activeLine")).toHaveText(target)

  await editor.press("Control+d")
  await editor.press("Control+d")
  await expect(surface.locator(".cm-cursor")).toHaveCount(2)

  await editor.press("Control+h")
  await expect(panel.getByRole("textbox", { name: "Replace", exact: true })).toBeFocused()
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-editor-find.png`), animations: "disabled" })
  expect(await page.evaluate(() => (window as unknown as CspWindow).violations)).toEqual([])
})

test("Find in the tab bar opens the panel on a touch screen", async ({ page }, info) => {
  test.skip(info.project.name !== "phone", "the button shows on touch screens only")
  const editor = await openEditor(page, "editor-find-phone")
  const surface = page.locator(".cm-editor", { has: editor })
  const panel = surface.locator(".cm-panel.cm-search")

  await page.getByRole("button", { name: "Find", exact: true }).tap()
  const search = panel.getByRole("textbox", { name: "Find", exact: true })
  await expect(search).toBeFocused()
  expect(await panel.evaluate(element => element.scrollWidth <= element.clientWidth)).toBe(true)
  for (const field of await panel.getByRole("textbox").all()) {
    expect(await field.evaluate(element => getComputedStyle(element).fontSize)).toBe(PHONE_FONT_SIZE)
    expect((await box(field)).height).toBeGreaterThanOrEqual(TOUCH_TARGET)
  }
  for (const button of await panel.getByRole("button").all()) {
    const { width, height } = await box(button)
    expect(width).toBeGreaterThanOrEqual(TOUCH_TARGET)
    expect(height).toBeGreaterThanOrEqual(TOUCH_TARGET)
  }
  await search.pressSequentially(NEEDLE)
  await search.press("Enter")
  await expect(surface.locator(".cm-searchMatch-selected")).toBeInViewport()
  await editor.press("Control+g")
  const goTo = surface.locator(".cm-panel.cm-goto-line").getByRole("textbox")
  await expect(goTo).toBeFocused()
  expect(await goTo.evaluate(element => getComputedStyle(element).fontSize)).toBe(PHONE_FONT_SIZE)
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-editor-find.png`), animations: "disabled" })
  expect(await page.evaluate(() => (window as unknown as CspWindow).violations)).toEqual([])
})
