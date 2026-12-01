import { test, expect, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { startSession } from "./actions"

const LIB_FILES = 60
const LIB_COMMIT = "Add lib"
const PINNED_ROW = "[data-sticky-row]"
const PKG = "pkg"
const LIB = "pkg/lib"
const CHANGES_GROUP = "Changes"
/** How many rows the tree scrolls past its folders, deep among their files. */
const SCROLLED_ROWS = 20
const KEY_STEPS = 4
/** How far a row may sit above the pinned rows' bottom edge, for rounding. */
const EDGE_TOLERANCE_PX = 1
const GIT_TIMEOUT = 20_000
const exec = promisify(execFile)

const libFile = (index: number) => `f${String(index).padStart(2, "0")}.ts`

/** A repository whose one commit adds `pkg/lib/` with many files beside `pkg/zz.ts`, all `changed` since. */
async function fixture(name: string, changed: boolean) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, name)
  const git = async (...args: string[]) => (await exec("git", args, { cwd: root, env: runtime.env })).stdout.trim()
  const lib = join(root, "pkg", "lib")
  const write = (text: string) => Promise.all([
    ...Array.from({ length: LIB_FILES }, (_, index) => writeFile(join(lib, libFile(index)), `export const value = "${text}"\n`)),
    writeFile(join(root, "pkg", "zz.ts"), `export const zz = "${text}"\n`),
  ])
  await mkdir(lib, { recursive: true })
  await writeFile(join(root, "README.md"), "# Sticky folders\n")
  await write("first")
  await git("init", "-q", "-b", "main")
  await git("config", "user.name", "Sticky test")
  await git("config", "user.email", "sticky@example.invalid")
  await git("config", "commit.gpgsign", "false")
  await git("add", ".")
  await git("commit", "-q", "-m", LIB_COMMIT)
  if (changed) await write("changed")
  return { runtime, root, git }
}

async function signIn(page: Page, runtime: { binary: string; env: Record<string, string>; project: string }, cwd: string) {
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, cwd)
  return new URL(page.url()).pathname
}

const pinnedPaths = (scroller: Locator) => scroller.locator(PINNED_ROW).evaluateAll(rows => rows.map(row => row.getAttribute("data-sticky-path")))
const scrollTo = (scroller: Locator, top: number) => scroller.evaluate((element, to) => { element.scrollTop = to }, top)

test("folders pin over the files tree while their files scroll, and a pinned folder scrolls back or folds", async ({ page }, info) => {
  test.setTimeout(120_000)
  const { runtime, root } = await fixture(`sticky-files-${info.project.name}`, false)
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  const session = await signIn(page, runtime, root)
  await page.goto(`${session}?panel=files`)
  const tree = page.getByRole("tree", { name: "Worktree files" })
  const scroller = tree.locator("..")
  const lib = tree.getByRole("treeitem", { name: "lib", exact: true })
  await tree.getByRole("treeitem", { name: PKG, exact: true }).click()
  await lib.click()
  await expect(tree.getByRole("treeitem", { name: libFile(0), exact: true })).toBeVisible()
  const rowHeight = (await lib.boundingBox())!.height

  await scrollTo(scroller, rowHeight * SCROLLED_ROWS)
  await expect.poll(() => pinnedPaths(scroller)).toEqual([PKG, LIB])
  await scroller.locator(`[data-sticky-path="${LIB}"]`).getByText("lib", { exact: true }).click()
  await expect(lib).toBeFocused()
  await expect.poll(() => pinnedPaths(scroller)).toEqual([])

  await scrollTo(scroller, rowHeight * SCROLLED_ROWS)
  await expect.poll(() => pinnedPaths(scroller)).toEqual([PKG, LIB])
  const top = (await scroller.boundingBox())!.y
  const band = 2 * rowHeight
  await tree.getByRole("treeitem", { name: libFile(SCROLLED_ROWS), exact: true }).focus()
  for (let step = 1; step <= KEY_STEPS; step++) {
    await page.keyboard.press("ArrowUp")
    const reached = tree.getByRole("treeitem", { name: libFile(SCROLLED_ROWS - step), exact: true })
    await expect(reached).toBeFocused()
    await expect.poll(async () => (await reached.boundingBox())!.y, "a row the keyboard reaches is never under the pinned folders").toBeGreaterThanOrEqual(top + band - EDGE_TOLERANCE_PX)
  }

  await scroller.locator(`[data-sticky-path="${LIB}"] button`).click()
  await expect(lib).toHaveAttribute("aria-expanded", "false")
  await expect(lib).toBeInViewport()
  await expect.poll(() => pinnedPaths(scroller)).toEqual([])
  expect(errors).toEqual([])
})

test("change groups, their folders and an expanded commit pin over Source Control while their rows scroll", async ({ page }, info) => {
  test.skip(info.project.name === "phone", "The phone's Source Control panel is too short to pin three rows")
  test.setTimeout(120_000)
  const { runtime, root, git } = await fixture(`sticky-scm-${info.project.name}`, true)
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  const session = await signIn(page, runtime, root)
  await page.goto(`${session}?panel=changes`)

  const changes = page.getByTestId("workbench-changes")
  await expect(changes.getByRole("button", { name: `Git status M ${LIB}/${libFile(0)}`, exact: true })).toBeVisible({ timeout: GIT_TIMEOUT })
  await changes.evaluate(element => { element.scrollTop = element.scrollHeight / 2 })
  await expect.poll(() => pinnedPaths(changes)).toEqual([CHANGES_GROUP, PKG, LIB])

  const graph = page.getByRole("tree", { name: "Commit graph" })
  const graphScroller = graph.locator("..")
  const commit = graph.getByRole("treeitem", { name: LIB_COMMIT, exact: true })
  await commit.click()
  const folder = graph.getByRole("treeitem", { name: LIB, exact: true })
  await expect(folder).toBeVisible()
  await scrollTo(graphScroller, (await folder.boundingBox())!.height * SCROLLED_ROWS)
  await expect.poll(() => pinnedPaths(graphScroller)).toEqual([await git("rev-parse", "HEAD"), PKG, LIB])
  await graphScroller.locator(PINNED_ROW).first().locator("button").click()
  await expect(commit).toHaveAttribute("aria-expanded", "false")
  await expect.poll(() => pinnedPaths(graphScroller)).toEqual([])
  expect(errors).toEqual([])
})
