import { test, expect, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

const FILE = "occurrences.ts"
const WORD = "total"
const COMMITTED = "const total = 1\nexport const sum = total + total\n"
const CHANGED = "const total = 2\nexport const sum = total + total\n"
const MATCHES_PER_SIDE = 3
const DELETED_OCCURRENCE = "dv-occurrence"
const exec = promisify(execFile)

async function openSession(page: Page, name: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, name)
  const git = (...args: string[]) => exec("git", args, { cwd: root, env: runtime.env })
  await mkdir(root, { recursive: true })
  await writeFile(join(root, FILE), COMMITTED)
  await git("init", "-q", "-b", name)
  await git("config", "user.name", "Occurrences test")
  await git("config", "user.email", "occurrences@example.invalid")
  await git("config", "commit.gpgsign", "false")
  await git("add", ".")
  await git("commit", "-q", "-m", "test: fixture")
  await writeFile(join(root, FILE), CHANGED)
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

/** Clicks the middle of the last `word` on the last line of `content`. */
async function clickWord(page: Page, content: Locator, word: string) {
  const line = content.locator(".cm-line").filter({ hasText: word }).last()
  await expect(line).toBeVisible()
  const { x, y } = await line.evaluate((element, word) => {
    const walker = document.createTreeWalker(element, NodeFilter.SHOW_TEXT)
    let found: Text | null = null
    for (let node = walker.nextNode(); node; node = walker.nextNode()) if (node.nodeValue!.includes(word)) found = node as Text
    const range = document.createRange()
    const at = found!.nodeValue!.lastIndexOf(word)
    range.setStart(found!, at)
    range.setEnd(found!, at + word.length)
    const box = range.getBoundingClientRect()
    return { x: box.x + box.width / 2, y: box.y + box.height / 2 }
  }, word)
  await page.mouse.click(x, y)
}

const matches = (content: Locator) => content.locator(".cm-selectionMatch")
const deletedMatches = (page: Page) => page.evaluate(name => CSS.highlights.get(name)?.size ?? 0, DELETED_OCCURRENCE)

test("a click in a word highlights its matches in the editor and in diffs", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "the check clicks with a fine pointer")
  test.setTimeout(120_000)
  const session = await openSession(page, `occurrences-${info.project.name}`)

  await page.goto(`${session}?file=${FILE}`)
  const editor = page.getByRole("textbox", { name: `Editor for ${FILE}`, exact: true })
  await expect(editor).toContainText("total + total")
  await clickWord(page, editor, WORD)
  await expect(matches(editor).filter({ hasText: WORD })).toHaveCount(MATCHES_PER_SIDE)
  await clickWord(page, editor, "=")
  await expect(matches(editor)).toHaveCount(0)

  await page.goto(`${session}?diff=${FILE}`)
  const diff = page.getByRole("region", { name: `Diff for ${FILE}`, exact: true }).filter({ visible: true })
  const after = diff.getByRole("textbox", { name: `After ${FILE}`, exact: true })
  await expect(after).toContainText("total + total")
  const layout = page.getByRole("radiogroup", { name: "Diff layout", exact: true })
  await layout.getByRole("radio", { name: "Unified", exact: true }).click()
  await expect(diff).toHaveAttribute("data-layout", "unified")
  const removed = diff.locator(".dv-deleted-line")
  await expect(removed).toHaveCount(1)
  const plain = await removed.screenshot({ animations: "disabled" })
  await clickWord(page, after, WORD)
  await expect(matches(after)).toHaveCount(MATCHES_PER_SIDE)
  await expect.poll(() => deletedMatches(page)).toBe(1)
  expect((await removed.screenshot({ animations: "disabled" })).equals(plain)).toBe(false)
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-occurrences-unified.png`), animations: "disabled" })

  await layout.getByRole("radio", { name: "Split", exact: true }).click()
  await expect(diff).toHaveAttribute("data-layout", "split")
  await expect.poll(() => deletedMatches(page)).toBe(0)
  const before = diff.getByRole("textbox", { name: `Before ${FILE}`, exact: true })
  await clickWord(page, before, WORD)
  await expect(matches(before)).toHaveCount(MATCHES_PER_SIDE)
  await expect(matches(after)).toHaveCount(MATCHES_PER_SIDE)
  await clickWord(page, after, "sum")
  await expect(matches(before)).toHaveCount(1)
  await expect(matches(after)).toHaveCount(1)
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-occurrences-split.png`), animations: "disabled" })
})
