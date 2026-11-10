import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

const GIT_TIMEOUT = 20_000
const MERGE = "Merge branch 'feature/login'"
const COMMITTED = "Add c"
const PICKED = "Topic change"
const NESTED = "src/app/main.ts"
const NESTED_COMMIT = "Add main"
const RENAMED = "renamed.ts"
const TRACKED = "Edit the readme"
const RELEASE = "v1.0"
const PATCH = "v1.0.1"
const exec = promisify(execFile)

async function fixture(name: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, name)
  const env = { ...runtime.env, GIT_AUTHOR_NAME: "Ada Lovelace", GIT_AUTHOR_EMAIL: "ada@example.invalid", GIT_COMMITTER_NAME: "Ada Lovelace", GIT_COMMITTER_EMAIL: "ada@example.invalid" }
  const git = async (...args: string[]) => (await exec("git", args, { cwd: root, env })).stdout.trim()
  const commit = async (file: string, text: string, message: string) => { await writeFile(join(root, file), text); await git("add", "."); await git("commit", "-q", "-m", message) }
  await mkdir(root, { recursive: true })
  await git("init", "-q", "-b", "main")
  await git("config", "user.name", "Ada Lovelace")
  await git("config", "user.email", "ada@example.invalid")
  await git("config", "commit.gpgsign", "false")
  await commit("README.md", "# Demo\n", "Initial commit")
  await commit("a.ts", "export const a = 1\n", "Add a")
  await mkdir(join(root, "src", "app"), { recursive: true })
  await commit(NESTED, "export const main = 1\n", NESTED_COMMIT)
  await git("switch", "-q", "-c", "feature/login")
  await commit("login.ts", "export const login = 1\n", "Add login form")
  await commit("login.ts", "export const login = 2\n", "Validate login input")
  await git("switch", "-q", "main")
  await commit("b.ts", "export const b = 1\n", "Add b")
  await git("merge", "-q", "--no-ff", "feature/login", "-m", MERGE)
  await git("switch", "-q", "-c", "topic")
  await commit("topic.ts", "export const topic = 1\n", PICKED)
  await git("switch", "-q", "main")
  return { runtime, root, git }
}

async function signIn(page: Page, runtime: { binary: string; env: Record<string, string>; project: string }, cwd: string) {
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  if (!await page.getByTestId("cwd").isVisible()) await page.getByText("Advanced directory", { exact: true }).click()
  await page.getByTestId("cwd").fill(cwd)
  await page.getByTestId("new-session").click()
  await expect(page.getByTestId("prompt")).toBeVisible()
  return new URL(page.url()).pathname
}

test("commit, amend, undo and stash in the sidebar, then browse, search and cherry-pick in the graph tab", async ({ page }, info) => {
  test.setTimeout(120_000)
  const { runtime, root, git } = await fixture(`scm-${info.project.name}`)
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  const session = await signIn(page, runtime, root)
  await page.goto(`${session}?panel=changes`)

  const sidebarGraph = page.getByRole("tree", { name: "Commit graph" })
  const merge = sidebarGraph.getByRole("treeitem", { name: MERGE, exact: true })
  await expect(merge).toBeVisible()
  expect(await merge.locator("svg path").count()).toBeGreaterThanOrEqual(2)
  await expect(merge.locator("svg circle").first()).toBeAttached()

  const changes = page.getByRole("region", { name: "Changes", exact: true })
  const message = page.getByRole("textbox", { name: "Commit message", exact: true })
  const moreCommitActions = page.getByRole("button", { name: "More commit actions", exact: true })
  await writeFile(join(root, "c.ts"), "export const c = 1\n")
  const staged = page.getByRole("region", { name: "Staged Changes", exact: true })
  await changes.getByRole("button", { name: "Stage c.ts", exact: true }).click()
  await expect(staged.getByRole("button", { name: "Unstage c.ts", exact: true })).toBeVisible()
  await message.fill(COMMITTED)
  await message.press("Control+Enter")
  await expect.poll(() => git("log", "-1", "--format=%s"), { timeout: GIT_TIMEOUT }).toBe(COMMITTED)
  await expect(message).toHaveValue("")

  await writeFile(join(root, "d.ts"), "export const d = 1\n")
  await changes.getByRole("button", { name: "Stage d.ts", exact: true }).click()
  await expect(staged.getByRole("button", { name: "Unstage d.ts", exact: true })).toBeVisible()
  await moreCommitActions.click()
  await page.getByRole("menuitem", { name: "Commit (Amend)", exact: true }).click()
  await expect.poll(() => git("show", "--name-only", "--format=%s", "HEAD"), { timeout: GIT_TIMEOUT }).toBe(`${COMMITTED}\n\nc.ts\nd.ts`)

  await moreCommitActions.click()
  await page.getByRole("menuitem", { name: "Undo Last Commit…", exact: true }).click()
  await page.getByRole("dialog", { name: "Undo last commit?", exact: true }).getByRole("button", { name: "Undo Commit", exact: true }).click()
  await expect.poll(() => git("log", "-1", "--format=%s"), { timeout: GIT_TIMEOUT }).toBe(MERGE)
  await expect(message).toHaveValue(COMMITTED)
  expect(await git("diff", "--cached", "--name-only")).toBe("c.ts\nd.ts")

  const stashMenu = async (item: string) => {
    await page.getByRole("button", { name: "More Actions…", exact: true }).click()
    await page.getByRole("menuitem", { name: "Stash", exact: true }).click()
    await page.getByRole("menu").last().getByRole("menuitem", { name: item, exact: true }).click()
  }
  await stashMenu("Stash (Include Untracked)")
  await page.getByRole("dialog", { name: "Stash (Include Untracked)", exact: true }).getByRole("button", { name: "Stash", exact: true }).click()
  await expect.poll(() => git("stash", "list"), { timeout: GIT_TIMEOUT }).toContain("stash@{0}")
  expect(await git("status", "--porcelain")).toBe("")
  await stashMenu("Pop Latest Stash")
  await expect.poll(() => git("stash", "list"), { timeout: GIT_TIMEOUT }).toBe("")
  await expect(staged.getByRole("button", { name: "Unstage d.ts", exact: true })).toBeVisible()
  await message.press("Control+Enter")
  await expect.poll(() => git("log", "-1", "--format=%s"), { timeout: GIT_TIMEOUT }).toBe(COMMITTED)

  await page.getByRole("button", { name: "More Actions…", exact: true }).click()
  await page.getByRole("menuitem", { name: "Open Graph", exact: true }).click()
  await expect(page.getByTestId("graph-tab")).toHaveAttribute("aria-selected", "true")
  const commits = page.getByRole("grid", { name: "Commits", exact: true })
  const row = (name: string) => commits.getByRole("row", { name, exact: true })
  await expect(row(COMMITTED)).toBeVisible()
  expect(await row(MERGE).locator("svg path").count()).toBeGreaterThanOrEqual(2)

  await commits.focus()
  await page.keyboard.press("ArrowDown")
  await page.keyboard.press("ArrowDown")
  await expect(row(MERGE)).toHaveAttribute("aria-selected", "true")
  await page.keyboard.press("ArrowDown")
  await expect(row("Add b")).toHaveAttribute("aria-selected", "true")
  const details = page.getByRole("region", { name: "Commit details", exact: true })
  await expect(details).toContainText("1 file changed")
  await details.getByRole("list", { name: "Changed files", exact: true }).getByRole("listitem", { name: "b.ts, A", exact: true }).click()
  await expect(page.getByTestId("diff-tab").filter({ hasText: "b.ts" })).toHaveAttribute("aria-selected", "true")
  await page.getByTestId("graph-tab").click()

  const search = page.getByRole("textbox", { name: "Search commits", exact: true })
  await search.fill("validate LOGIN")
  await expect(row("Validate login input")).toHaveAttribute("aria-selected", "true")
  await expect(page.getByRole("status").filter({ hasText: "1 of 1" })).toBeVisible()
  await search.fill("no commit says this")
  await expect(search).toHaveAttribute("aria-invalid", "true")
  await search.fill("")

  await page.getByRole("button", { name: "Graph source: Auto", exact: true }).click()
  await page.getByRole("menuitemradio", { name: "All Branches", exact: true }).click()
  await row(PICKED).click({ button: "right" })
  await page.getByRole("menuitem", { name: "Cherry Pick…", exact: true }).click()
  await page.getByRole("dialog").getByRole("button", { name: "Cherry Pick", exact: true }).click()
  await expect.poll(() => git("log", "-1", "--format=%s"), { timeout: GIT_TIMEOUT }).toBe(PICKED)
  expect(await git("branch", "--show-current")).toBe("main")

  await page.goto(`${session}?panel=changes`)
  await writeFile(join(root, "README.md"), "# Demo, edited\n")
  await message.fill(TRACKED)
  await message.locator("xpath=ancestor::form").getByRole("button", { name: "Commit Tracked", exact: true }).click()
  await expect.poll(() => git("log", "-1", "--format=%s"), { timeout: GIT_TIMEOUT }).toBe(TRACKED)
  expect(await git("status", "--porcelain")).toBe("")

  await git("tag", RELEASE)
  await git("tag", PATCH)
  await sidebarGraph.getByRole("treeitem", { name: TRACKED, exact: true }).getByRole("button", { name: "2 more refs", exact: true }).click()
  await page.getByRole("menuitem", { name: PATCH, exact: true }).click()
  await page.getByRole("menuitem", { name: "Delete Tag…", exact: true }).click()
  await page.getByRole("dialog", { name: `Delete tag ${PATCH}?`, exact: true }).getByRole("button", { name: "Delete Tag", exact: true }).click()
  await expect.poll(() => git("tag", "--list"), { timeout: GIT_TIMEOUT }).toBe(RELEASE)
  await sidebarGraph.getByRole("treeitem", { name: "Add a", exact: true }).click({ button: "right" })
  await page.getByRole("menuitem", { name: "Show in Graph", exact: true }).click()
  await expect(row("Add a")).toHaveAttribute("aria-selected", "true")
  await page.getByTestId("graph-tab").locator("..").getByTestId("close-tab").click()
  await expect(page.getByTestId("graph-tab")).toHaveCount(0)

  await page.goto(`${session}?panel=changes`)
  await sidebarGraph.getByRole("treeitem", { name: NESTED_COMMIT, exact: true }).click()
  const nested = sidebarGraph.getByRole("treeitem", { name: `${NESTED}, A`, exact: true })
  await expect(sidebarGraph.getByRole("treeitem", { name: "src/app", exact: true })).toHaveAttribute("aria-expanded", "true")
  await nested.hover()
  await nested.getByRole("button", { name: `Open File ${NESTED}`, exact: true }).click()
  if (info.project.name === "phone") await page.getByRole("navigation", { name: "Workspace", exact: true }).getByRole("button", { name: "Files", exact: true }).click()
  const files = page.getByRole("tree", { name: "Worktree files", exact: true })
  await expect(files.getByRole("treeitem", { name: "main.ts", exact: true })).toHaveAttribute("aria-current", "true")
  await expect(files.getByRole("treeitem", { name: "src/app", exact: true })).toHaveAttribute("aria-expanded", "true")

  await page.goto(`${session}?panel=changes`)
  await git("mv", "a.ts", RENAMED)
  const renamed = (group: typeof changes) => group.getByRole("button", { name: `Git status R ${RENAMED}`, exact: true })
  await expect(renamed(staged)).toContainText("← a.ts")
  await expect(page.getByRole("button", { name: "Git status D a.ts", exact: true })).toHaveCount(0)
  await staged.getByRole("button", { name: `Unstage ${RENAMED}`, exact: true }).click()
  await expect(renamed(changes)).toContainText("← a.ts")
  await changes.getByRole("button", { name: `Stage ${RENAMED}`, exact: true }).click()
  await expect.poll(() => git("status", "--porcelain"), { timeout: GIT_TIMEOUT }).toBe(`R  a.ts -> ${RENAMED}`)
  await renamed(staged).click()
  await expect(page.getByTestId("diff-tab").filter({ hasText: `a.ts → ${RENAMED}` })).toHaveAttribute("aria-selected", "true")
  expect(errors).toEqual([])
})
