import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { GAP_LABELS, PDF_CHANGES, PDF_PAGES } from "../src/diff/visual/pdf-words"
import { startSession } from "./actions"
import { pdfFile } from "./pdf"

const REPORT = "report.pdf"
const BEFORE = "before.pdf"
const AFTER = "after.pdf"
const SUMMARY = "1 page changed, 1 page added"
const CHANGED_ROW = "Page 3 → 4"
const exec = promisify(execFile)

const page = (line: string) => ({ lines: [line] })
const APPLES = page("Apples grow in the orchard")
const BRIDGES = page("Bridges span the valley")
const before = pdfFile([APPLES, BRIDGES, page("Wires reach every house")], { binary: true })
const after = pdfFile([APPLES, page("Dolphins swim by the boats"), BRIDGES, page("Wires reach every barn")], { binary: true })

async function signIn(page: Page, runtime: { binary: string; env: Record<string, string>; project: string }, cwd: string) {
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, cwd)
  return new URL(page.url()).pathname
}

/** That the PDF diff on show pairs the pages, sets the inserted page beside a gap, and boxes the
 * changed words on both sides of their page. */
async function expectPdfDiff(page: Page) {
  const changes = page.getByRole("region", { name: PDF_CHANGES, exact: true }).filter({ visible: true })
  await expect(changes.getByRole("status")).toHaveText(SUMMARY)
  const pages = page.getByRole("region", { name: PDF_PAGES, exact: true }).filter({ visible: true })
  const rows = pages.getByTestId("pdf-diff-row")
  await expect(rows).toHaveCount(4)
  await expect(rows.nth(1)).toHaveAttribute("data-change", "added")
  await expect(rows.nth(1).getByRole("note")).toHaveText(GAP_LABELS.old)
  await expect(rows.nth(1).getByRole("figure", { name: "After, page 2", exact: true })).toHaveAttribute("data-change", "added")
  const changed = changes.getByRole("button", { name: new RegExp(`^${CHANGED_ROW}`) })
  await expect(changed).toContainText("house")
  await expect(changed).toContainText("barn")
  await changed.click()
  for (const name of ["Before, page 3", "After, page 4"]) {
    const figure = rows.nth(3).getByRole("figure", { name, exact: true })
    await expect(figure.locator('[data-change="changed"]').first()).toBeVisible()
    await expect(figure.locator("canvas[data-ready]")).toHaveCount(1)
  }
}

test("a PDF's diff lines up its pages, boxes what changed, and compares two selected PDFs", async ({ page, context }, info) => {
  test.setTimeout(120_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, `pdf-diff-${info.project.name}`)
  const git = async (...args: string[]) => (await exec("git", args, { cwd: root, env: runtime.env })).stdout.trim()
  const errors: string[] = []
  const external: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  context.on("request", request => {
    if (new URL(request.url()).origin !== runtime.origin) external.push(request.url())
  })
  await mkdir(root, { recursive: true })
  for (const [name, bytes] of [[REPORT, before], [BEFORE, before], [AFTER, after]] as const) await writeFile(join(root, name), bytes)
  await git("init", "-q", "-b", "main")
  await git("config", "user.name", "PDF test")
  await git("config", "user.email", "pdf@example.invalid")
  await git("config", "commit.gpgsign", "false")
  await git("add", ".")
  await git("commit", "-q", "-m", "test: PDF fixtures")
  await writeFile(join(root, REPORT), after)
  const session = await signIn(page, runtime, root)

  await page.goto(`${session}?panel=changes`)
  await page.getByRole("region", { name: "Changes", exact: true }).getByRole("button", { name: `Git status M ${REPORT}`, exact: true }).click()
  const modes = page.getByRole("radiogroup", { name: "Diff view", exact: true }).filter({ visible: true })
  await expect(modes.getByRole("radio", { name: "Visual", exact: true })).toHaveAttribute("aria-checked", "true")
  await expectPdfDiff(page)
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-pdf-diff.png`), animations: "disabled" })
  await modes.getByRole("radio", { name: "Hex", exact: true }).click()
  await expect(page.getByRole("grid", { name: `After: ${REPORT}`, exact: true })).toBeVisible()
  await modes.getByRole("radio", { name: "Visual", exact: true }).click()

  await page.goto(`${session}?panel=files`)
  const tree = page.getByRole("tree", { name: "Worktree files" }).filter({ visible: true })
  const bottomBar = page.getByRole("navigation", { name: "Workspace", exact: true })
  const command = async (path: string, item: string) => {
    if (info.project.use.isMobile) {
      await bottomBar.getByRole("button", { name: "Files", exact: true }).click()
      await tree.getByRole("button", { name: `Actions for ${path}`, exact: true }).click()
    } else await tree.getByRole("treeitem", { name: new RegExp(`^${path.replaceAll(".", "\\.")}( |$)`) }).click({ button: "right" })
    await page.getByRole("menuitem", { name: item, exact: true }).click()
  }
  await command(BEFORE, "Select for compare")
  await command(AFTER, "Compare with selected")
  await expect(page.locator(`[data-testid="diff-tab"][data-path="${AFTER}"]`)).toHaveAttribute("aria-selected", "true")
  await expectPdfDiff(page)

  expect(errors).toEqual([])
  expect(external).toEqual([])
})
