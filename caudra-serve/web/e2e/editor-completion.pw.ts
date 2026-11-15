import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

const FILE = "totals.py"
const WORD = "zebra_total"
const LINES = [`${WORD} = 0`, "def add(amount):", `    return ${WORD} + amount`]
const COMPLETIONS = ".cm-tooltip-autocomplete"
const exec = promisify(execFile)

type CspWindow = Window & { violations: string[] }

async function openEditor(page: Page) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, "editor-completion")
  await mkdir(root, { recursive: true })
  await writeFile(join(root, FILE), `${LINES.join("\n")}\n`)
  await exec("git", ["init", "-b", "editor-completion"], { cwd: root, env: runtime.env })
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
  await expect(editor).toContainText("return")
  return editor
}

test("completion opens while typing by default", async ({ page }) => {
  const editor = await openEditor(page)
  await expect(page.locator(".cm-gutter-lint")).toBeVisible()
  await editor.locator(".cm-line").last().click()
  await page.keyboard.type("zeb")
  await expect(page.locator(COMPLETIONS).getByRole("option", { name: WORD, exact: false }).first()).toBeVisible()
  await editor.press("Escape")
  await editor.press("Tab")
  await expect(editor.locator(".cm-line").last()).toContainText("zeb")
  expect(await page.evaluate(() => (window as unknown as CspWindow).violations)).toEqual([])
})

test("the manual setting keeps Ctrl+Space completion without opening while typing", async ({ page, isMobile }) => {
  await page.addInitScript(() => localStorage.setItem("caudra-editor-auto-completion", "off"))
  const editor = await openEditor(page)
  const list = page.locator(COMPLETIONS)
  await editor.locator(".cm-line").last().click()
  await page.keyboard.type("zeb")
  await expect(list).toHaveCount(0)

  await editor.press("Control+Space")
  const option = list.getByRole("option", { name: WORD, exact: false }).first()
  await expect(option).toBeVisible()
  const box = (await option.boundingBox())!
  expect(await page.evaluate(({ x, y }) => document.elementFromPoint(x, y)?.closest(".cm-tooltip-autocomplete") !== null, { x: box.x + box.width / 2, y: box.y + box.height / 2 })).toBe(true)

  if (isMobile) await option.tap()
  else await option.click()
  await expect(list).toHaveCount(0)
  await expect.poll(() => editor.locator(".cm-line").last().textContent()).toBe(WORD)
  await editor.press("Enter")
  await page.keyboard.type("ze")
  await expect(list).toHaveCount(0)
  expect(await page.evaluate(() => (window as unknown as CspWindow).violations)).toEqual([])
})
