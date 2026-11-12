import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

const FILE = "main.py"
const ZERO_WIDTH_SPACE = "\u200b"
const LINES = ["def main():", `    value = 1${ZERO_WIDTH_SPACE}`, "    return value  "]
const INDENT = "    "
const exec = promisify(execFile)

type CspWindow = Window & { violations: string[] }

async function openEditor(page: Page) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, "editor-invisibles")
  await mkdir(root, { recursive: true })
  await writeFile(join(root, FILE), `${LINES.join("\n")}\n`)
  await exec("git", ["init", "-b", "editor-invisibles"], { cwd: root, env: runtime.env })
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
  await expect(editor).toContainText("return value")
  return editor
}

test("the editor shows hidden characters and trailing spaces, and indents as the file does", async ({ page }) => {
  const editor = await openEditor(page)
  await expect(editor.locator(".cm-specialChar")).toHaveCount(1)
  await expect(editor.locator(".cm-trailingSpace")).toHaveCount(1)

  await editor.locator(".cm-line").first().click()
  await editor.press("Home")
  await editor.press("Tab")
  await expect.poll(() => editor.locator(".cm-line").first().textContent()).toBe(`${INDENT}${LINES[0]}`)
  expect(await page.evaluate(() => (window as unknown as CspWindow).violations)).toEqual([])
})
