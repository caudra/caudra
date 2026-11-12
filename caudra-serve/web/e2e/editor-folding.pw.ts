import { test, expect, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

const FILE = "fold.ts"
const OUTER = "function outer() {"
const INNER = "  function inner() {"
const INNER_LINE = 50
const INNER_END = 150
const OUTER_END = 200
const LINES = Array.from({ length: OUTER_END }, (_, index) => {
  const line = index + 1
  if (line === 1) return OUTER
  if (line === INNER_LINE) return INNER
  if (line === INNER_END) return "  }"
  if (line === OUTER_END) return "}"
  return `${line > INNER_LINE && line < INNER_END ? "    " : "  "}const value_${line} = ${line}`
})
const ALL_ROWS = OUTER_END + 1
const OUTER_ROWS = ALL_ROWS - (OUTER_END - 1)
const INNER_ROWS = ALL_ROWS - (INNER_END - INNER_LINE)
const FOLD_OUTER = `Fold lines 1–${OUTER_END}`
const UNFOLD_OUTER = `Unfold lines 1–${OUTER_END}`
const FOLD_INNER = `Fold lines ${INNER_LINE}–${INNER_END}`
const SEARCH_LINE = 120
const TOUCH_TARGET = 44
const exec = promisify(execFile)

type TestWindow = Window & { violations: string[] }

async function openEditor(page: Page, name: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, name)
  await mkdir(root, { recursive: true })
  await writeFile(join(root, FILE), `${LINES.join("\n")}\n`)
  await exec("git", ["init", "-b", name], { cwd: root, env: runtime.env })
  await page.addInitScript(() => {
    (window as unknown as TestWindow).violations = []
    document.addEventListener("securitypolicyviolation", event => (window as unknown as TestWindow).violations.push(`${event.violatedDirective} ${event.blockedURI}`))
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
  await expect(editor).toContainText(OUTER)
  const surface = page.locator(".cm-editor", { has: editor })
  return { editor, surface, gutters: surface.locator(".cm-gutters") }
}

const errorsOf = (page: Page) => {
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  page.on("console", message => { if (message.type() === "error" && message.text().includes("editor")) errors.push(message.text()) })
  return errors
}

const textRight = (locator: Locator) => locator.evaluate(element => {
  const range = document.createRange()
  range.selectNodeContents(element)
  return range.getBoundingClientRect().right
})

test("folds by chevron, key and chord, the minimap drops folded rows, and sticky scroll skips a folded header", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "the keys and the minimap need a desktop")
  const errors = errorsOf(page)
  const { editor, surface, gutters } = await openEditor(page, "editor-folding")
  const minimap = surface.locator(".cm-minimap")
  const placeholder = editor.getByRole("button", { name: "Unfold", exact: true })
  const foldOuter = gutters.getByRole("button", { name: FOLD_OUTER, exact: true })
  const unfoldOuter = gutters.getByRole("button", { name: UNFOLD_OUTER, exact: true })
  await expect(minimap).toHaveAttribute("data-rows", String(ALL_ROWS))

  await editor.locator(".cm-line").first().click()
  await page.mouse.move(0, 0)
  await expect(foldOuter).toHaveCSS("opacity", "0")
  await gutters.hover()
  await expect(foldOuter).toHaveCSS("opacity", "1")
  await foldOuter.click()
  await expect(unfoldOuter).toBeVisible()
  await expect(editor).not.toContainText("value_2 ")
  await expect(minimap).toHaveAttribute("data-rows", String(OUTER_ROWS))
  await page.mouse.move(0, 0)
  await expect(unfoldOuter).toHaveCSS("opacity", "1")
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-editor-folding.png`), animations: "disabled" })
  await placeholder.click()
  await expect(foldOuter).toBeVisible()
  await expect(minimap).toHaveAttribute("data-rows", String(ALL_ROWS))
  await expect(editor).toBeFocused()

  await editor.press("ControlOrMeta+Home")
  await editor.press("Control+Shift+BracketLeft")
  await expect(minimap).toHaveAttribute("data-rows", String(OUTER_ROWS))
  await editor.press("Control+Shift+BracketRight")
  await expect(minimap).toHaveAttribute("data-rows", String(ALL_ROWS))

  await editor.press("Control+k")
  await editor.press("Control+0")
  await expect(unfoldOuter).toBeVisible()
  await expect(minimap).toHaveAttribute("data-rows", String(OUTER_ROWS))
  await editor.press("Control+k")
  await editor.press("Control+j")
  await expect(minimap).toHaveAttribute("data-rows", String(ALL_ROWS))

  await editor.press("Control+k")
  await editor.press("Control+0")
  await editor.press("Control+f")
  const search = surface.locator(".cm-panel.cm-search").getByRole("textbox", { name: "Find", exact: true })
  await search.pressSequentially(`value_${SEARCH_LINE} `)
  await search.press("Enter")
  await expect(surface.locator(".cm-searchMatch-selected")).toBeInViewport()
  await expect(minimap).toHaveAttribute("data-rows", String(ALL_ROWS))
  await search.press("Escape")

  await editor.press("Control+g")
  const goTo = surface.locator(".cm-panel.cm-goto-line").getByRole("textbox")
  await goTo.fill(String(INNER_LINE))
  await goTo.press("Enter")
  const scroller = surface.locator(".cm-scroller")
  await scroller.evaluate((element, text) => {
    const line = [...element.querySelectorAll(".cm-line")].find(candidate => candidate.textContent === text)!
    const lineHeight = line.getBoundingClientRect().height
    element.scrollTop += line.getBoundingClientRect().top - element.getBoundingClientRect().top - lineHeight / 2
  }, INNER)
  const pinned = surface.locator(".cm-sticky-band .cm-sticky-text")
  await expect(pinned).toHaveText([OUTER, INNER])
  const number = surface.locator(".cm-sticky-band .cm-sticky-gutter").first()
  const lineNumber = surface.locator(".cm-lineNumbers .cm-gutterElement", { hasText: /^\d+$/ }).last()
  expect(Math.abs(await textRight(number) - await textRight(lineNumber))).toBeLessThan(1)
  await expect(gutters.getByRole("button", { name: FOLD_INNER, exact: true })).toHaveCount(1)
  await page.keyboard.press("Control+Shift+BracketLeft")
  await expect(minimap).toHaveAttribute("data-rows", String(INNER_ROWS))
  await expect(pinned).toHaveText([OUTER])

  expect(errors).toEqual([])
  expect(await page.evaluate(() => (window as unknown as TestWindow).violations)).toEqual([])
})

test("a tap on a chevron folds on a touch screen, and a tap on the placeholder unfolds", async ({ page }, info) => {
  test.skip(info.project.name !== "phone", "the chevrons always show on touch screens")
  const errors = errorsOf(page)
  const { editor, gutters } = await openEditor(page, "editor-folding-phone")
  const foldOuter = gutters.getByRole("button", { name: FOLD_OUTER, exact: true })
  await expect(foldOuter).toHaveCSS("opacity", "1")
  const target = (await foldOuter.boundingBox())!
  expect(target.width).toBeGreaterThanOrEqual(TOUCH_TARGET)
  expect(target.height).toBeGreaterThanOrEqual(TOUCH_TARGET)
  const header = editor.locator(".cm-line").first()
  const lineHeight = (await header.boundingBox())!.height
  await foldOuter.tap()
  await expect(gutters.getByRole("button", { name: UNFOLD_OUTER, exact: true })).toBeVisible()
  expect((await header.boundingBox())!.height, "the placeholder keeps the line's height").toBe(lineHeight)
  await expect(editor).not.toContainText("value_2 ")
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-editor-folding.png`), animations: "disabled" })
  await editor.getByRole("button", { name: "Unfold", exact: true }).tap()
  await expect(foldOuter).toBeVisible()
  await expect(editor).toContainText("value_2 ")
  expect(errors).toEqual([])
  expect(await page.evaluate(() => (window as unknown as TestWindow).violations)).toEqual([])
})
