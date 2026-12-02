import { test, expect, type Page, type TestInfo } from "@playwright/test"
import { execFile } from "node:child_process"
import { access, mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"
import { startSession } from "./actions"

const FILE = "report.typ"
const CHAPTER = "chapter.typ"
const PDF = "report.pdf"
const COMPILES = "= Report\n\nThe first version.\n"
const INCLUDES_A_CHAPTER = `= Report\n\n#include "${CHAPTER}"\n`
const ONE_PAGE_CHAPTER = "The first chapter.\n"
const TWO_PAGE_CHAPTER = "The first chapter.\n#pagebreak()\nThe second page.\n"
const BROKEN = "#nowhere-defined"
const THREE_PAGES = (second: string) => `= Report\n\nThe first page.\n#pagebreak()\n${second}\n#pagebreak()\nThe third page.\n`
const SECOND_PAGE = "The second page."
const SECOND_PAGE_EDITED = "The second page, edited."
const LOADING = "Loading PDF…"
const UNKNOWN_VARIABLE = "unknown variable"
const KEPT_PDF = "Showing the last version that compiled."
const COMPILE_TIMEOUT = 60_000
const exec = promisify(execFile)

/** Opens `FILE` in a session on a new repository of `files`, and gives its root, editor and
 * preview. */
async function openDocument(page: Page, info: TestInfo, name: string, files: Record<string, string>) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, `${name}-${info.project.name}`)
  await mkdir(root, { recursive: true })
  await exec("git", ["init", "-q", "-b", "main"], { cwd: root, env: runtime.env })
  for (const [path, contents] of Object.entries(files)) await writeFile(join(root, path), contents)
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, root)
  await page.goto(`${new URL(page.url()).pathname}?file=${FILE}`)
  const editor = page.getByRole("textbox", { name: `Editor for ${FILE}`, exact: true })
  const preview = page.getByRole("region", { name: "Typst preview", exact: true })
  return { root, editor, preview }
}

test("a .typ file previews its PDF, marks errors after a save, and keeps the last PDF that compiled", async ({ page }, info) => {
  test.setTimeout(180_000)
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  const { root, editor, preview } = await openDocument(page, info, "typst-preview", { [FILE]: COMPILES })
  const firstPage = preview.locator('canvas[aria-label="Page 1"]')
  await expect(editor).toContainText("The first version.")
  await expect(firstPage).toHaveAttribute("data-ready", "true", { timeout: COMPILE_TIMEOUT })

  await editor.press("ControlOrMeta+End")
  await page.keyboard.type(BROKEN)
  await editor.press("ControlOrMeta+s")
  await expect.poll(() => readFile(join(root, FILE), "utf8")).toContain(BROKEN)

  await expect(editor.locator(".cm-lintRange-error")).toHaveCount(1, { timeout: COMPILE_TIMEOUT })
  await expect(preview.getByRole("list", { name: "Typst problems", exact: true })).toContainText(UNKNOWN_VARIABLE)
  await expect(preview.getByRole("status")).toHaveText(KEPT_PDF)
  await expect(firstPage).toHaveAttribute("data-ready", "true")
  await expect(access(join(root, PDF))).rejects.toThrow()
  expect(errors).toEqual([])
})

test("a change to a file the document includes compiles the preview again", async ({ page }, info) => {
  test.setTimeout(180_000)
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  const { root, preview } = await openDocument(page, info, "typst-include", { [FILE]: INCLUDES_A_CHAPTER, [CHAPTER]: ONE_PAGE_CHAPTER })
  const pageNumber = preview.getByRole("spinbutton", { name: "Page number", exact: true })
  await expect(preview.locator('canvas[aria-label="Page 1"]')).toHaveAttribute("data-ready", "true", { timeout: COMPILE_TIMEOUT })
  await expect(pageNumber).toHaveAttribute("max", "1")

  await writeFile(join(root, CHAPTER), TWO_PAGE_CHAPTER)

  await expect(pageNumber).toHaveAttribute("max", "2", { timeout: COMPILE_TIMEOUT })
  expect(errors).toEqual([])
})

test("a recompile keeps the place read in the preview and never shows it loading", async ({ page }, info) => {
  test.setTimeout(180_000)
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  const { root, preview } = await openDocument(page, info, "typst-keep-place", { [FILE]: THREE_PAGES(SECOND_PAGE) })
  const stage = preview.locator(".pdf-stage")
  const secondPage = preview.locator('[data-testid="pdf-page"][data-page="2"]')
  await expect(preview.locator('canvas[aria-label="Page 1"]')).toHaveAttribute("data-ready", "true", { timeout: COMPILE_TIMEOUT })
  const place = await stage.evaluate(view => {
    const slot = view.children[1] as HTMLElement
    view.scrollTop = slot.offsetTop + slot.offsetHeight / 2
    return view.scrollTop
  })
  await expect(secondPage.locator(".textLayer")).toContainText(SECOND_PAGE)
  await preview.evaluate((region, loading) => {
    const seen = { loading: false }
    Object.assign(window, { previewSeen: seen })
    new MutationObserver(() => { seen.loading ||= region.textContent?.includes(loading) ?? false })
      .observe(region, { subtree: true, childList: true, characterData: true })
  }, LOADING)

  await writeFile(join(root, FILE), THREE_PAGES(SECOND_PAGE_EDITED))

  await expect(secondPage.locator(".textLayer")).toContainText(SECOND_PAGE_EDITED, { timeout: COMPILE_TIMEOUT })
  expect(Math.abs(await stage.evaluate(view => view.scrollTop) - place)).toBeLessThanOrEqual(1)
  expect(await page.evaluate(() => (window as unknown as { previewSeen: { loading: boolean } }).previewSeen.loading)).toBe(false)
  await expect(preview.getByText(LOADING)).toHaveCount(0)
  expect(errors).toEqual([])
})
