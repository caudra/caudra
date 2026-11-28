import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { chooseTab } from "./tabs"
import { startSession } from "./actions"

const GIT_TIMEOUT = 20_000
const CONFLICTED = "notes.txt"
const BASE = "a\nb\nc\n"
const CURRENT = "a\nb main\nc\n"
const INCOMING = "a\nb feature\nc\n"
const FEATURE_COMMIT = "Feature change"
const CHANGED_ONE = "one changed"
const CONFLICTS = "1 conflicting file. Merging feature into main stops for you to resolve them."
const COMMIT_TO_CHECK = "Commit your changes to check mergeability."
const PREVIEW_NOTE = "Preview of merging feature into main. Nothing is written."
const IN_PROGRESS = "A merge is in progress."
const exec = promisify(execFile)

/** `main` and `feature` changed `notes.txt` apart, and each added a file, beside two files and two folders to compare. */
async function fixture(name: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, name)
  const env = { ...runtime.env, GIT_AUTHOR_NAME: "Ada Lovelace", GIT_AUTHOR_EMAIL: "ada@example.invalid", GIT_COMMITTER_NAME: "Ada Lovelace", GIT_COMMITTER_EMAIL: "ada@example.invalid" }
  const git = async (...args: string[]) => (await exec("git", args, { cwd: root, env })).stdout.trim()
  const commit = async (message: string, files: Record<string, string>) => {
    for (const [file, text] of Object.entries(files)) {
      await mkdir(join(root, file, ".."), { recursive: true })
      await writeFile(join(root, file), text)
    }
    await git("add", ".")
    await git("commit", "-q", "-m", message)
  }
  await mkdir(root, { recursive: true })
  await git("init", "-q", "-b", "main")
  await git("config", "user.name", "Ada Lovelace")
  await git("config", "user.email", "ada@example.invalid")
  await git("config", "commit.gpgsign", "false")
  await commit("Base", {
    [CONFLICTED]: BASE, "one.txt": "one\n", "two.txt": "two\n",
    "left/x.ts": "export const side = 'left'\n", "right/x.ts": "export const side = 'right'\n",
  })
  await git("switch", "-q", "-c", "feature")
  await commit(FEATURE_COMMIT, { [CONFLICTED]: INCOMING, "feature.ts": "export const feature = 1\n" })
  await git("switch", "-q", "main")
  await commit("Main change", { [CONFLICTED]: CURRENT, "main.ts": "export const main = 1\n" })
  return { runtime, root, git }
}

async function signIn(page: Page, runtime: { binary: string; env: Record<string, string>; project: string }, cwd: string) {
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, cwd)
  return new URL(page.url()).pathname
}

test("compares branches from the merge base or directly, previews the conflict, and aborts the conflicted merge", async ({ page }) => {
  test.setTimeout(120_000)
  const { runtime, root, git } = await fixture(`compare-branches-${test.info().project.name}`)
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  const session = await signIn(page, runtime, root)
  await page.goto(`${session}?panel=changes`)

  await page.getByRole("button", { name: "More Actions…", exact: true }).filter({ visible: true }).click()
  await page.getByRole("menuitem", { name: "Compare Branches…", exact: true }).click()
  await expect(page.getByTestId("compare-tab")).toHaveAttribute("aria-selected", "true")
  await expect(page.getByRole("button", { name: "Base: feature", exact: true })).toBeVisible()
  await page.getByRole("button", { name: "Swap Sides", exact: true }).click()
  await expect(page.getByRole("button", { name: "Base: main", exact: true })).toBeVisible()
  await expect(page.getByRole("button", { name: "Head: feature", exact: true })).toBeVisible()
  await expect(page.getByText("1 ahead, 1 behind", { exact: true })).toBeVisible()

  const files = page.getByRole("tab", { name: /^Files changed/ })
  const section = (path: string) => page.getByRole("region", { name: path, exact: true })
  await expect(files).toHaveText("Files changed (2)")
  await expect(section(CONFLICTED)).toBeVisible()
  await expect(section("feature.ts")).toBeVisible()
  await expect(section("main.ts")).toHaveCount(0)
  const from = page.getByRole("group", { name: "Compare from", exact: true })
  await from.getByRole("button", { name: "Direct", exact: true }).click()
  await expect(files).toHaveText("Files changed (3)")
  await expect(section("main.ts")).toBeVisible()
  await from.getByRole("button", { name: "Since merge base", exact: true }).click()
  await expect(files).toHaveText("Files changed (2)")
  await page.getByRole("tab", { name: "Commits (1)", exact: true }).click()
  await expect(page.getByRole("list", { name: "Commits", exact: true })).toContainText(FEATURE_COMMIT)

  const mergeability = page.getByRole("region", { name: "Mergeability", exact: true })
  await page.getByRole("button", { name: "Head: feature", exact: true }).click()
  await page.getByRole("dialog", { name: "Compare", exact: true }).getByRole("option", { name: /^Working tree/ }).click()
  await expect(mergeability.getByRole("status")).toHaveText(COMMIT_TO_CHECK)
  await page.getByRole("button", { name: "Head: Working tree", exact: true }).click()
  const picker = page.getByRole("dialog", { name: "Compare", exact: true })
  await picker.getByRole("textbox", { name: "Revision", exact: true }).fill("feature")
  await picker.getByRole("textbox", { name: "Revision", exact: true }).press("Enter")
  await expect(mergeability.getByRole("status")).toHaveText(CONFLICTS)

  await mergeability.getByRole("button", { name: `Preview Conflict in ${CONFLICTED}`, exact: true }).click()
  await expect(page.getByTestId("merge-preview-tab")).toHaveAttribute("aria-selected", "true")
  await expect(page.getByText(PREVIEW_NOTE, { exact: true })).toBeVisible()
  await expect(page.getByRole("region", { name: "Result", exact: true })).toBeVisible()
  expect(await git("status", "--porcelain")).toBe("")
  await chooseTab(page, scope => scope.getByTestId("compare-tab"))

  await mergeability.getByRole("button", { name: "Merge", exact: true }).click()
  await page.getByRole("dialog", { name: "Merge feature into main?", exact: true }).getByRole("button", { name: "Merge", exact: true }).click()
  await expect(page.getByTestId("merge-tab")).toHaveAttribute("aria-selected", "true")
  await expect.poll(() => git("status", "--porcelain"), { timeout: GIT_TIMEOUT }).toContain(`UU ${CONFLICTED}`)

  await page.goto(`${session}?panel=changes`)
  await expect(page.getByText(IN_PROGRESS).filter({ visible: true })).toBeVisible()
  await page.getByRole("button", { name: "Abort Merge", exact: true }).filter({ visible: true }).click()
  await page.getByRole("dialog", { name: "Abort Merge?", exact: true }).getByRole("button", { name: "Abort Merge", exact: true }).click()
  await expect.poll(() => git("status", "--porcelain"), { timeout: GIT_TIMEOUT }).toBe("")
  await expect(git("rev-parse", "-q", "--verify", "MERGE_HEAD")).rejects.toThrow()
  await expect(page.getByText(IN_PROGRESS).filter({ visible: true })).toHaveCount(0)
  expect(errors).toEqual([])
})

test("Files compares two selected files in a diff, two folders in a compare tab, and a file with a revision", async ({ page }) => {
  test.setTimeout(120_000)
  const { runtime, root } = await fixture(`compare-files-${test.info().project.name}`)
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  const session = await signIn(page, runtime, root)
  await page.goto(`${session}?panel=files`)
  const tree = page.getByRole("tree", { name: "Worktree files" }).filter({ visible: true })
  const bottomBar = page.getByRole("navigation", { name: "Workspace", exact: true })
  /** Runs a command from a row's menu in Files, which a phone shows again after opening a tab. A reload would drop the selection. */
  const command = async (path: string, item: string) => {
    if (test.info().project.use.isMobile) {
      await bottomBar.getByRole("button", { name: "Files", exact: true }).click()
      await tree.getByRole("button", { name: `Actions for ${path}`, exact: true }).click()
    } else await tree.getByRole("treeitem", { name: new RegExp(`^${path.replaceAll(".", "\\.")}( |$)`) }).click({ button: "right" })
    await page.getByRole("menuitem", { name: item, exact: true }).click()
  }
  const diffTab = (path: string) => page.locator(`[data-testid="diff-tab"][data-path="${path}"]`)

  await command("one.txt", "Select for compare")
  await command("two.txt", "Compare with selected")
  await expect(diffTab("two.txt")).toHaveAttribute("aria-selected", "true")
  await expect(page.getByText("one.txt (Working tree) ↔ two.txt (Working tree)")).toBeVisible()
  await expect(page.getByLabel("Diff for two.txt", { exact: true })).toContainText("two")

  await command("left", "Select for compare")
  await command("right", "Compare with selected")
  await expect(page.getByTestId("compare-tab")).toHaveAttribute("aria-selected", "true")
  await expect(page.getByRole("region", { name: "left/x.ts → right/x.ts", exact: true })).toBeVisible()
  await expect(page.getByRole("region", { name: "Diff for right/x.ts", exact: true })).toContainText("'right'")
  await expect(page.getByRole("region", { name: "Mergeability", exact: true })).toHaveCount(0)

  await writeFile(join(root, "one.txt"), `${CHANGED_ONE}\n`)
  await command("one.txt", "Compare with revision…")
  await page.getByRole("dialog", { name: "Compare with revision", exact: true }).getByRole("option", { name: /^HEAD/ }).click()
  await expect(diffTab("one.txt")).toHaveAttribute("aria-selected", "true")
  await expect(page.getByText("one.txt (HEAD) ↔ one.txt (Working tree)")).toBeVisible()
  await expect(page.getByLabel("Diff for one.txt", { exact: true })).toContainText(CHANGED_ONE)
  expect(errors).toEqual([])
})
