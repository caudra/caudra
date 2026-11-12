import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

const FILE = "find.txt"
const HIDDEN = "hidden_needle"
const REMOVED = "old_only_needle"
const ADDED = "new_only_needle"
const HIDDEN_LINE = 70
const CHANGED_LINE = 110
const LINES = Array.from({ length: 160 }, (_, index) => index === HIDDEN_LINE - 1 ? HIDDEN : index === CHANGED_LINE - 1 ? REMOVED : `context line ${index + 1}`)
const DELETED_FIND = "dv-find"
const DELETED_CURRENT = "dv-find-current"
const exec = promisify(execFile)

async function openSession(page: Page, name: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, name)
  const git = (...args: string[]) => exec("git", args, { cwd: root, env: runtime.env })
  await mkdir(root, { recursive: true })
  await writeFile(join(root, FILE), `${LINES.join("\n")}\n`)
  await git("init", "-q", "-b", name)
  await git("config", "user.name", "Diff find test")
  await git("config", "user.email", "diff-find@example.invalid")
  await git("config", "commit.gpgsign", "false")
  await git("add", FILE)
  await git("commit", "-q", "-m", "test: diff find fixture")
  await writeFile(join(root, FILE), `${LINES.map(line => line === REMOVED ? ADDED : line).join("\n")}\n`)
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  if (!await page.getByTestId("cwd").isVisible()) await page.getByText("Advanced directory", { exact: true }).click()
  await page.getByTestId("cwd").fill(root)
  await page.getByTestId("new-session").click()
  await expect(page.getByTestId("prompt")).toBeVisible()
  await page.waitForURL(/\/sessions\/[^/?]+/)
  return new URL(page.url()).pathname
}

test("find opens unchanged folds and highlights both sides without leaving the diff", async ({ page }, info) => {
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  await page.addInitScript(() => {
    const violations: string[] = []
    Object.assign(window, { findViolations: violations })
    document.addEventListener("securitypolicyviolation", event => violations.push(event.violatedDirective))
  })
  const session = await openSession(page, `diff-find-${info.project.name}`)
  await page.goto(`${session}?diff=${FILE}`)
  const diff = page.getByRole("region", { name: `Diff for ${FILE}`, exact: true }).filter({ visible: true })
  await expect(diff).toBeVisible()
  const layout = page.getByRole("radiogroup", { name: "Diff layout", exact: true })
  if (info.project.name === "desktop") await layout.getByRole("radio", { name: "Unified", exact: true }).click()
  await expect(diff).toHaveAttribute("data-layout", "unified")
  await expect(diff.locator(".dv-fold").first()).toBeVisible()
  await expect(diff.locator(".cm-line").filter({ hasText: HIDDEN })).toHaveCount(0)
  const trigger = diff.getByRole("button", { name: "Find in diff", exact: true })
  await trigger.click()
  const bar = diff.getByRole("search", { name: "Find in diff" })
  const input = bar.getByRole("textbox", { name: "Find in diff" })
  const counter = bar.getByRole("status")
  await expect(input).toBeFocused()
  await input.fill(HIDDEN)
  await expect(counter).toHaveText("1 of 1")
  const current = diff.locator(".dv-find-current")
  await expect(current).toHaveText(HIDDEN)
  await expect(current).toBeInViewport()
  if (info.project.name === "phone") {
    const toggleBox = (await trigger.boundingBox())!
    const barBox = (await bar.boundingBox())!
    expect(barBox.y).toBeGreaterThanOrEqual(toggleBox.y + toggleBox.height)
    expect(await bar.evaluate(element => element.scrollWidth <= element.clientWidth)).toBe(true)
    expect(await input.evaluate(element => getComputedStyle(element).fontSize)).toBe("16px")
    for (const button of await bar.getByRole("button").all()) {
      const box = (await button.boundingBox())!
      expect(box.width).toBeGreaterThanOrEqual(44)
      expect(box.height).toBeGreaterThanOrEqual(44)
    }
  }
  await input.fill(REMOVED)
  await expect(counter).toHaveText("1 of 1")
  const removed = diff.locator(`[data-old-line="${CHANGED_LINE}"]`)
  await expect(removed).toBeInViewport()
  const deletedMatches = (name: string) => page.evaluate(name => Array.from(CSS.highlights.get(name) ?? [], range => range.toString()), name)
  await expect.poll(() => deletedMatches(DELETED_FIND)).toEqual([REMOVED])
  await expect.poll(() => deletedMatches(DELETED_CURRENT)).toEqual([REMOVED])
  expect(await removed.evaluate((element, name) => getComputedStyle(element, `::highlight(${name})`).backgroundColor, DELETED_CURRENT)).not.toBe("rgba(0, 0, 0, 0)")
  await input.fill("_needle")
  await expect(counter).toHaveText("1 of 3")
  await input.press("Enter")
  await expect(counter).toHaveText("2 of 3")
  await input.press("F3")
  await expect(counter).toHaveText("3 of 3")
  await input.press("Shift+Enter")
  await expect(counter).toHaveText("2 of 3")
  await input.press("Shift+F3")
  await expect(counter).toHaveText("1 of 3")
  await bar.getByRole("button", { name: "Regular expression", exact: true }).click()
  await input.fill("[")
  await expect(input).toHaveAttribute("aria-invalid", "true")
  await expect(counter).toHaveText("Invalid regular expression")
  await expect.poll(() => deletedMatches(DELETED_FIND)).toEqual([])
  await bar.getByRole("button", { name: "Regular expression", exact: true }).click()
  await input.fill(REMOVED)
  await input.press("Escape")
  await expect(bar).toHaveCount(0)
  await expect(trigger).toBeFocused()
  await expect.poll(() => deletedMatches(DELETED_FIND)).toEqual([])
  await expect(diff.locator(".dv-find-match")).toHaveCount(0)

  if (info.project.name === "desktop") {
    await layout.getByRole("radio", { name: "Split", exact: true }).click()
    await expect(diff).toHaveAttribute("data-layout", "split")
    const before = diff.getByRole("textbox", { name: `Before ${FILE}`, exact: true })
    await before.focus()
    await before.press("ControlOrMeta+f")
    await expect(input).toBeFocused()
    await expect(counter).toHaveText("1 of 1")
    await expect(before.locator(".dv-find-current")).toHaveText(REMOVED)
    await expect(before.locator(".dv-find-current")).toBeInViewport()
    await expect(diff.getByRole("textbox", { name: `After ${FILE}`, exact: true }).locator(".dv-find-match")).toHaveCount(0)
    await input.press("Escape")
    await expect(before).toBeFocused()
  }
  await trigger.focus()
  await trigger.press("ControlOrMeta+f")
  await expect(input).toBeFocused()
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-diff-find.png`), animations: "disabled" })
  expect(errors).toEqual([])
  expect(await page.evaluate(() => Reflect.get(window, "findViolations"))).toEqual([])
})
