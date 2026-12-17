import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { finger } from "./finger"
import { chooseTab, expectTabCount } from "./tabs"
import { startSession } from "./actions"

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
const TWO_FILES = "Add x and y"
const OLDER = "Older Commit (→)"
const NEWER = "Newer Commit (←)"
const HOSTED_REMOTE = "https://github.com/example/demo.git"
const OPEN_ON_HOST = "Open on github.com"
const COMMIT_ACTIONS = "Commit actions"
const SHALLOW_DEPTH = "2"
const SHALLOW_NOTICE = "History is shallow: older commits were not cloned"
const EDGE_COMMIT = "Add b"
const NOT_CLONED = "(not in this shallow clone)"
const HUNKS_FILE = "hunks.ts"
const HUNKS_COMMIT = "Add hunks"
const HUNK_LINES = Array.from({ length: 20 }, (_, index) => `export const line${index + 1} = ${index + 1}`)
const HUNK_EDITS = new Set([1, 17])
const EDIT_SUFFIX = " + 100"
const MERGED_TIP = "Validate login input"
const MERGED_INTO_MAIN = "Merged into origin/main"
const UPSTREAM_WORK = "Upstream work"
/** More commits than a reload of the graph reads in one page. */
const DEEP_STEPS = 260
const OLDEST_STEP = "Step 1"
const WHILE_AWAY = "Committed while away"
const WHILE_READING = "Committed while reading"
const AT_THE_TOP = "Committed at the top"
const JUMP_TO_LATEST = "Jump to latest"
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
  await startSession(page, cwd)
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
  await expect(staged).toBeVisible()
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
  // `git stash list` fails while the push or pop it races rewrites refs/stash, and the push writes
  // the stash before it cleans the worktree, so both are read until they settle.
  const stashes = () => git("stash", "list").catch((error: Error) => error.message)
  await expect.poll(stashes, { timeout: GIT_TIMEOUT }).toContain("stash@{0}")
  await expect.poll(() => git("status", "--porcelain"), { timeout: GIT_TIMEOUT }).toBe("")
  await stashMenu("Pop Latest Stash")
  await expect.poll(stashes, { timeout: GIT_TIMEOUT }).toBe("")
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
  await chooseTab(page, (scope) => scope.getByTestId("graph-tab"))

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
  const tracked = sidebarGraph.getByRole("treeitem", { name: TRACKED, exact: true })
  const refStack = tracked.getByRole("button", { name: /^3 refs: / })
  const [trackedBox, refStackBox] = await Promise.all([tracked.boundingBox(), refStack.boundingBox()])
  expect(refStackBox!.height).toBeLessThanOrEqual(trackedBox!.height)
  await refStack.hover()
  await tracked.getByRole("group", { name: /^3 refs: / }).getByRole("button", { name: PATCH, exact: true }).click()
  await page.getByRole("menuitem", { name: "Delete Tag…", exact: true }).click()
  await page.getByRole("dialog", { name: `Delete tag ${PATCH}?`, exact: true }).getByRole("button", { name: "Delete Tag", exact: true }).click()
  await expect.poll(() => git("tag", "--list"), { timeout: GIT_TIMEOUT }).toBe(RELEASE)
  await sidebarGraph.getByRole("treeitem", { name: "Add a", exact: true }).click({ button: "right" })
  await page.getByRole("menuitem", { name: "Show in Graph", exact: true }).click()
  await expect(row("Add a")).toHaveAttribute("aria-selected", "true")
  await page.getByTestId("graph-tab").locator("..").getByTestId("close-tab").click()
  await expectTabCount(page, (scope) => scope.getByTestId("graph-tab"), 0)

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

test("staging one hunk of two leaves the file both staged and changed, and reverting the other offers Undo", async ({ page }, info) => {
  test.setTimeout(120_000)
  const { runtime, root, git } = await fixture(`scm-hunks-${info.project.name}`)
  const text = (lines: string[]) => `${lines.join("\n")}\n`
  const edited = text(HUNK_LINES.map((line, index) => HUNK_EDITS.has(index) ? `${line}${EDIT_SUFFIX}` : line))
  await writeFile(join(root, HUNKS_FILE), text(HUNK_LINES))
  await git("add", HUNKS_FILE)
  await git("commit", "-q", "-m", HUNKS_COMMIT)
  await writeFile(join(root, HUNKS_FILE), edited)
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  const session = await signIn(page, runtime, root)
  await page.goto(`${session}?panel=changes`)

  const changes = page.getByRole("region", { name: "Changes", exact: true })
  const staged = page.getByRole("region", { name: "Staged Changes", exact: true })
  const row = (group: typeof changes) => group.getByRole("button", { name: `Git status M ${HUNKS_FILE}`, exact: true })
  await row(changes).click()
  const diffTab = page.getByTestId("diff-tab").filter({ hasText: HUNKS_FILE })
  await expect(diffTab).toHaveAttribute("aria-selected", "true")
  await page.getByRole("button", { name: "Open file", exact: true }).filter({ visible: true }).click()
  await expect(page.getByRole("textbox", { name: `Editor for ${HUNKS_FILE}`, exact: true })).toContainText(EDIT_SUFFIX)
  const showChanges = async () => { if (info.project.name === "phone") await page.getByRole("navigation", { name: "Workspace", exact: true }).getByRole("button", { name: "Changes", exact: true }).click() }
  await showChanges()
  await row(changes).click()
  await expect(diffTab).toHaveAttribute("aria-selected", "true")
  const diff = page.getByRole("region", { name: `Diff for ${HUNKS_FILE}`, exact: true }).filter({ visible: true })
  const button = (name: string) => diff.getByRole("button", { name, exact: true })
  const after = diff.getByRole("textbox", { name: `After ${HUNKS_FILE}`, exact: true })
  await expect(after).toHaveAttribute("contenteditable", "true")
  await expect(button("Stage hunk")).toHaveCount(2)
  await button("Stage hunk").first().click()
  await expect.poll(() => git("status", "--porcelain"), { timeout: GIT_TIMEOUT }).toBe(`MM ${HUNKS_FILE}`)
  await showChanges()
  await expect(row(staged)).toBeVisible()
  await expect(row(changes)).toBeVisible()
  expect(await git("diff", "--cached", "--unified=0")).toContain(`+export const line2 = 2${EDIT_SUFFIX}`)
  await row(changes).click()

  await expect(button("Revert hunk")).toHaveCount(1)
  await button("Revert hunk").click()
  await expect.poll(() => git("status", "--porcelain"), { timeout: GIT_TIMEOUT }).toBe(`M  ${HUNKS_FILE}`)
  await expect(button("Revert hunk")).toHaveCount(0)
  expect(await readFile(join(root, HUNKS_FILE), "utf8")).not.toContain(`line18 = 18${EDIT_SUFFIX}`)
  await expect(after).toHaveText(`${HUNK_LINES.length} unchanged lines`)
  await page.locator("[data-sonner-toast]").filter({ hasText: `Reverted a hunk of ${HUNKS_FILE}` }).getByRole("button", { name: "Undo", exact: true }).click()
  await expect.poll(() => readFile(join(root, HUNKS_FILE), "utf8"), { timeout: GIT_TIMEOUT }).toBe(edited)
  await expect(button("Revert hunk")).toHaveCount(1)
  expect(errors).toEqual([])
})

async function openGraph(page: Page, session: string) {
  await page.goto(`${session}?panel=changes`)
  await page.getByRole("button", { name: "More Actions…", exact: true }).click()
  await page.getByRole("menuitem", { name: "Open Graph", exact: true }).click()
  await expect(page.getByTestId("graph-tab")).toHaveAttribute("aria-selected", "true")
  return page.getByRole("grid", { name: "Commits", exact: true })
}

test("a commit opens in a tab of its own, with every file's diff, its parents and its page on the code host", async ({ page }, info) => {
  test.setTimeout(120_000)
  const { runtime, root, git } = await fixture(`scm-commit-${info.project.name}`)
  await writeFile(join(root, "x.ts"), "export const x = 1\n")
  await writeFile(join(root, "y.ts"), "export const y = 1\n")
  await git("add", ".")
  await git("commit", "-q", "-m", TWO_FILES)
  await git("remote", "add", "origin", HOSTED_REMOTE)
  const head = await git("rev-parse", "HEAD")
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  const session = await signIn(page, runtime, root)

  const commits = await openGraph(page, session)
  const row = (name: string) => commits.getByRole("row", { name, exact: true })
  await row(TWO_FILES).click()
  const details = page.getByRole("region", { name: "Commit details", exact: true })
  await details.getByRole("button", { name: COMMIT_ACTIONS, exact: true }).click()
  await expect(page.getByRole("menuitem", { name: OPEN_ON_HOST, exact: true })).toBeVisible()
  await page.keyboard.press("Escape")
  await row(TWO_FILES).click({ button: "right" })
  await expect(page.getByRole("menuitem", { name: OPEN_ON_HOST, exact: true })).toBeVisible()
  await page.keyboard.press("Escape")

  await commits.focus()
  await page.keyboard.press("Enter")
  const commitTab = page.getByTestId("commit-tab").filter({ hasText: TWO_FILES })
  await expect(commitTab).toHaveAttribute("aria-selected", "true")
  await expect(commitTab).toContainText(head.slice(0, 7))
  const header = page.locator('header[aria-label="Commit"]').filter({ visible: true })
  await expect(header).toContainText(head)
  const mergeTab = page.getByTestId("commit-tab").filter({ hasText: MERGE })
  const sidebarGraph = page.getByRole("tree", { name: "Commit graph", exact: true })
  const sidebarRow = (name: string) => sidebarGraph.getByRole("treeitem", { name, exact: true })
  const followed = async (shown: string, gone?: string) => {
    if (info.project.use.isMobile) return
    await expect(sidebarRow(shown)).toHaveAttribute("aria-current", "true")
    await expect(sidebarRow(shown)).toHaveAttribute("aria-expanded", "true")
    await expect(sidebarRow(shown)).toBeInViewport()
    if (gone) await expect(sidebarRow(gone)).toHaveAttribute("aria-expanded", "false")
    expect(await sidebarGraph.evaluate(tree => tree.contains(document.activeElement))).toBe(false)
  }
  await followed(TWO_FILES)
  const stepsTo = async (button: string, step: () => Promise<void>, shown: typeof commitTab, gone: typeof commitTab) => {
    await expect(header.getByRole("button", { name: button, exact: true })).toBeEnabled()
    await step()
    await expect(shown).toHaveAttribute("aria-selected", "true")
    await expect(gone).toHaveCount(0)
  }
  await stepsTo(OLDER, () => page.keyboard.press("ArrowRight"), mergeTab, commitTab)
  await expect(header).toContainText(MERGE)
  await followed(MERGE, TWO_FILES)
  await stepsTo(NEWER, () => page.keyboard.press("ArrowLeft"), commitTab, mergeTab)
  await followed(TWO_FILES, MERGE)
  if (info.project.use.hasTouch) {
    const box = (await header.boundingBox())!
    const touch = await finger(page)
    const hold = (...xs: number[]) => touch.hold(...xs.map(x => [box.x + box.width * x, box.y + box.height / 2] as const))
    const peek = page.getByTestId("commit-peek")

    await expect(header.getByRole("button", { name: OLDER, exact: true })).toBeEnabled()
    await hold(0.8, 0.75, 0.65, 0.55)
    await expect(peek.filter({ hasText: MERGE })).toBeInViewport()
    await page.screenshot({ path: info.outputPath("mid-drag.png") })
    await touch.lift()
    await expect(peek).toHaveCount(0)
    await expect(commitTab).toHaveAttribute("aria-selected", "true")

    await stepsTo(OLDER, async () => { await hold(0.8, 0.6, 0.4, 0.2); await touch.lift() }, mergeTab, commitTab)
    await stepsTo(NEWER, async () => { await hold(0.2, 0.4, 0.6, 0.8); await touch.lift() }, commitTab, mergeTab)
    await touch.detach()
  }
  const file = (path: string) => page.getByRole("region", { name: path, exact: true }).filter({ visible: true })
  await expect(file("x.ts").getByLabel("Diff for x.ts")).toBeVisible()
  await expect(file("y.ts").getByLabel("Diff for y.ts")).toBeVisible()
  await file("x.ts").getByRole("button", { name: "x.ts", exact: true }).click()
  await expect(file("x.ts").getByRole("button", { name: "x.ts", exact: true })).toHaveAttribute("aria-expanded", "false")
  await expect(file("x.ts").getByLabel("Diff for x.ts")).toHaveCount(0)

  await page.context().route("https://github.com/**", route => route.fulfill({ body: "commit page" }))
  const popup = page.context().waitForEvent("page")
  await header.getByRole("button", { name: COMMIT_ACTIONS, exact: true }).click()
  await page.getByRole("menuitem", { name: OPEN_ON_HOST, exact: true }).click()
  await expect.poll(async () => (await popup).url()).toBe(`https://github.com/example/demo/commit/${head}`)
  await (await popup).close()

  await header.getByRole("button", { name: /^Open parent / }).click()
  await expect(mergeTab).toHaveAttribute("aria-selected", "true")
  if (!info.project.use.isMobile) {
    await sidebarRow(TWO_FILES).hover()
    const card = page.locator('[data-slot="hover-card-content"]').filter({ hasText: TWO_FILES })
    await card.screenshot({ path: info.outputPath("hover-card.png") })
    await card.getByRole("button", { name: "View Commit", exact: true }).click()
    await expect(commitTab).toHaveAttribute("aria-selected", "true")
    await expect(card).toHaveCount(0)
    await followed(TWO_FILES, MERGE)
  }
  expect(errors).toEqual([])
})

test("beside another pane, the graph opens commits there as one preview and keeps the keyboard", async ({ page }, info) => {
  test.skip(!!info.project.use.isMobile, "a phone shows one pane")
  test.setTimeout(120_000)
  const { runtime, root } = await fixture(`scm-panes-${info.project.name}`)
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  const session = await signIn(page, runtime, root)

  const commits = await openGraph(page, session)
  await page.getByTestId("graph-tab").click({ button: "right" })
  await page.getByRole("menuitem", { name: "Split right", exact: true }).click()
  const panes = page.getByTestId("main-tabs")
  await expect(panes).toHaveCount(2)
  const graphPane = panes.filter({ has: page.getByTestId("graph-tab") })
  const commitTab = (summary: string) => page.getByTestId("commit-tab").filter({ hasText: summary })

  await commits.getByRole("row", { name: EDGE_COMMIT, exact: true }).dblclick()
  await expect(commitTab(EDGE_COMMIT)).toHaveAttribute("aria-selected", "true")
  await expect(graphPane.getByTestId("commit-tab")).toHaveCount(0)
  await expect(page.getByTestId("graph-tab")).toHaveAttribute("aria-selected", "true")
  await expect(commits).toBeFocused()

  await commits.getByRole("row", { name: "Add a", exact: true }).dblclick()
  await expect(commitTab("Add a")).toHaveAttribute("aria-selected", "true")
  await expect(commitTab(EDGE_COMMIT)).toHaveCount(0)
  await expect(commits).toBeFocused()
  expect(errors).toEqual([])
})

test("a shallow clone notes where its history ends, its edge commit links no parent, and Fetch More brings the rest", async ({ page }, info) => {
  test.setTimeout(120_000)
  const { runtime, root } = await fixture(`scm-origin-${info.project.name}`)
  const clone = `${root}-shallow`
  await exec("git", ["clone", "-q", "--depth", SHALLOW_DEPTH, `file://${root}`, clone], { env: runtime.env })
  const session = await signIn(page, runtime, clone)

  const commits = await openGraph(page, session)
  await commits.getByRole("row", { name: EDGE_COMMIT, exact: true }).click()
  await commits.focus()
  await page.keyboard.press("Enter")
  await expect(page.getByTestId("commit-tab").filter({ hasText: EDGE_COMMIT })).toHaveAttribute("aria-selected", "true")
  const header = page.locator('header[aria-label="Commit"]').filter({ visible: true })
  await expect(header).toContainText(NOT_CLONED)
  await expect(header.getByRole("button", { name: /^Open parent / })).toHaveCount(0)

  await page.goto(`${session}?panel=changes`)
  const sidebarGraph = page.getByRole("tree", { name: "Commit graph" })
  const notice = page.getByRole("note").filter({ hasText: SHALLOW_NOTICE }).filter({ visible: true })
  await expect(notice).toBeVisible()
  await expect(sidebarGraph.getByRole("treeitem", { name: "Initial commit", exact: true })).toHaveCount(0)
  await notice.getByRole("button", { name: "Fetch More", exact: true }).click()
  await expect(notice).toHaveCount(0, { timeout: GIT_TIMEOUT })
  await expect(sidebarGraph.getByRole("treeitem", { name: "Initial commit", exact: true })).toBeAttached()
})

test("a merged branch and its upstream share one muted label, and Local + Upstreams adds what only upstreams reach", async ({ page }, info) => {
  test.setTimeout(120_000)
  const { runtime, root, git } = await fixture(`scm-remotes-${info.project.name}`)
  const clone = `${root}-clone`
  await exec("git", ["clone", "-q", `file://${root}`, clone], { env: runtime.env })
  const cloned = async (...args: string[]) => (await exec("git", args, { cwd: clone, env: runtime.env })).stdout.trim()
  await cloned("branch", "-q", "--track", "feature/login", "origin/feature/login")
  await cloned("branch", "-q", "--track", "topic", "origin/topic")
  await git("switch", "-q", "topic")
  await writeFile(join(root, "upstream.ts"), "export const upstream = 1\n")
  await git("add", ".")
  await git("commit", "-q", "-m", UPSTREAM_WORK)
  await git("switch", "-q", "main")
  await cloned("fetch", "-q")
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  const session = await signIn(page, runtime, clone)

  const commits = await openGraph(page, session)
  const row = (name: string) => commits.getByRole("row", { name, exact: true })
  const merged = row(MERGED_TIP).locator(`[title$="${MERGED_INTO_MAIN}"]`)
  await expect(merged).toContainText("feature/login")
  await expect(merged.getByLabel("origin/feature/login", { exact: true })).toBeVisible()
  await expect(merged.getByLabel("Merged", { exact: true })).toBeVisible()

  const choose = async (from: string, to: string) => {
    await page.getByRole("button", { name: `Graph source: ${from}`, exact: true }).click()
    await page.getByRole("menuitemradio", { name: to, exact: true }).click()
    await expect(page.getByRole("button", { name: `Graph source: ${to}`, exact: true })).toBeVisible()
  }
  await choose("Auto", "Local Branches")
  await expect(row(PICKED)).toBeVisible()
  await expect(row(UPSTREAM_WORK)).toHaveCount(0)
  await choose("Local Branches", "Local + Upstreams")
  await expect(row(UPSTREAM_WORK)).toBeVisible()
  await expect(row(PICKED).getByText("↓1", { exact: true })).toBeVisible()
  expect(errors).toEqual([])
})

test("deep in a history longer than a page, the graph keeps its place across a chat round trip and new commits, and jumps back to the newest", async ({ page }, info) => {
  test.setTimeout(180_000)
  const { runtime, root, git } = await fixture(`scm-deep-${info.project.name}`)
  await exec("sh", ["-c", `for step in $(seq 1 ${DEEP_STEPS}); do git commit -q --allow-empty -m "Step $step"; done`], { cwd: root, env: runtime.env })
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  const session = await signIn(page, runtime, root)

  const commits = await openGraph(page, session)
  const rows = commits.getByRole("rowgroup")
  const row = (name: string) => commits.getByRole("row", { name, exact: true })
  const oldest = row(OLDEST_STEP)
  await expect.poll(async () => {
    await rows.evaluate(element => { element.scrollTop = element.scrollHeight })
    return oldest.count()
  }, { timeout: GIT_TIMEOUT }).toBe(1)
  await oldest.click()
  await expect(oldest).toHaveAttribute("aria-selected", "true")
  const top = async () => (await oldest.boundingBox())!.y
  const before = await top()
  const jump = (count: number) => page.getByRole("button", { name: `${JUMP_TO_LATEST} · ${count} new`, exact: true })

  await chooseTab(page, scope => scope.getByTestId("chat-tab").first())
  await git("commit", "-q", "--allow-empty", "-m", WHILE_AWAY)
  await chooseTab(page, scope => scope.getByTestId("graph-tab"))
  await expect(jump(1)).toBeVisible({ timeout: GIT_TIMEOUT })
  await expect(oldest).toHaveAttribute("aria-selected", "true")
  expect(Math.abs(await top() - before)).toBeLessThanOrEqual(1)

  await git("commit", "-q", "--allow-empty", "-m", WHILE_READING)
  await expect(jump(2)).toBeVisible({ timeout: GIT_TIMEOUT })
  expect(Math.abs(await top() - before)).toBeLessThanOrEqual(1)

  await jump(2).click()
  await expect(row(WHILE_READING)).toBeInViewport()
  expect(await rows.evaluate(element => element.scrollTop)).toBe(0)
  await expect(commits).toBeFocused()
  await git("commit", "-q", "--allow-empty", "-m", AT_THE_TOP)
  await expect(row(AT_THE_TOP)).toBeInViewport({ timeout: GIT_TIMEOUT })
  await expect(page.getByRole("button", { name: new RegExp(`^${JUMP_TO_LATEST}`) })).toHaveCount(0)
  expect(errors).toEqual([])
})
