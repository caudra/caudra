import { expect, test } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, realpath, stat, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { PLACE_SEPARATOR } from "../client/src/projects/api"
import { ADD, CREATE_AND, INIT_GIT, OPEN, PROJECT_BADGE } from "../src/projects/folder-words"
import { SMOKE_PROMPT, SMOKE_REPLY } from "./model"
import { expectSessionList, showProjectList, startSession, unfold } from "./actions"

const exec = promisify(execFile)
const FILE = "notes.txt"
const BRANCH = "draft"
const CHANGED = "draft.txt"
const PICKED = "picked"
const HIDDEN = ".hidden"
const NESTED = "nested"
const INNER = "inner"
const MADE = "made"
const onBranch = (project: string) => new RegExp(`^${project}${PLACE_SEPARATOR}`)

test("a refusal and the removal dialog link what they name, and removing a project archives its session and closes its terminal and tabs", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "the sidebar's rows and dialog are the same on a phone")
  test.setTimeout(120_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const name = `removed-${info.project.name}`
  const root = join(runtime.project, name)
  await mkdir(root)
  await writeFile(join(root, FILE), "Removed with its project.\n")
  const git = (...args: string[]) => exec("git", args, { cwd: root, env: runtime.env })
  await git("init", "-b", "main")
  await git("config", "user.name", "Projects test")
  await git("config", "user.email", "projects@example.invalid")
  await git("config", "commit.gpgsign", "false")
  await git("add", ".")
  await git("commit", "-m", "test: project fixture")
  const linked = `${root}.worktrees/${BRANCH}`
  await git("worktree", "add", "-b", BRANCH, linked)
  await writeFile(join(linked, CHANGED), "Keeps the worktree.\n")
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))

  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, root)
  await page.getByTestId("prompt").fill(SMOKE_PROMPT)
  await page.getByTestId("prompt").press("Enter")
  await expect(page.getByText(SMOKE_REPLY, { exact: true })).toBeVisible({ timeout: 40_000 })
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
  const session = new URL(page.url()).pathname

  await page.getByRole("button", { name: "New tab", exact: true }).click()
  await page.getByTestId("new-terminal").click()
  await expect(page.locator(".xterm")).toHaveCount(1)
  await page.goto(`${session}?panel=files`)
  await page.getByRole("tree", { name: "Worktree files" }).getByRole("treeitem", { name: FILE, exact: true }).click()
  const editor = page.getByRole("textbox", { name: `Editor for ${FILE}`, exact: true })
  await expect(editor).toBeVisible()

  const row = (await showProjectList(page)).getByTestId("project-item").filter({ has: page.getByTestId("project").filter({ hasText: name }) })
  const worktree = row.getByTestId("worktree").filter({ hasText: BRANCH })
  await expect(row.getByTestId("project-worktrees")).toHaveText("2 worktrees")
  await unfold(row)
  await expect(worktree).toBeVisible()
  await expect(row.getByTestId("main-checkout")).toContainText("primary")
  await worktree.getByRole("button").first().click({ button: "right" })
  await page.getByRole("menuitem", { name: "Remove…", exact: true }).click()
  await page.getByTestId("remove-worktree-dialog").getByTestId("confirm-remove").click()
  await expect(row.getByTestId("refusal")).toContainText("uncommitted changes")
  await row.getByTestId("refusal-blockers").getByRole("button", { name: CHANGED, exact: true }).click()
  await expect(page.getByRole("tab", { name: new RegExp(CHANGED), selected: true })).toBeVisible()

  await row.getByTestId("project").hover()
  await row.getByTestId("project-actions").click()
  await page.getByTestId("remove-project").click()
  const dialog = page.getByTestId("remove-project-dialog")
  await expect(dialog).toContainText("Terminals (1)")
  await dialog.getByRole("button", { name, exact: true }).click()
  await expect(dialog).toHaveCount(0)
  await expect(page.locator('[data-testid="terminal-tab"][aria-selected="true"]')).toBeVisible()

  await row.getByTestId("project").hover()
  await row.getByTestId("project-actions").click()
  await page.getByTestId("remove-project").click()
  await expect(dialog).toContainText("Sessions to archive (1)")
  await expect(dialog).toContainText("Terminals (1)")
  await expect(dialog).toContainText(`Tabs on this page (2)`)
  await expect(dialog).toContainText(FILE)
  await dialog.getByTestId("confirm-remove-project").click()

  await expect(row).toHaveCount(0)
  await expect(page).toHaveURL((url) => url.pathname === "/")
  await expect(editor).toHaveCount(0)
  await expect(page.locator(".xterm")).toHaveCount(0)
  await page.getByTestId("scope-switcher").click()
  await expectSessionList(page)
  await page.getByText("Archived", { exact: true }).click()
  await expect(page.locator(`[data-testid="session-row"][data-session-id="${session.split("/").at(-1)}"]`)).toBeVisible()
  expect(errors).toEqual([])
})

test("the folder browser adds the folder it shows as a project and picks it, and shows hidden folders on request", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "the folder browser is the same dialog on a phone")
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const parent = join(runtime.project, `folders-${info.project.name}`)
  await mkdir(join(parent, PICKED), { recursive: true })
  await mkdir(join(parent, HIDDEN))
  const shown = await realpath(parent)
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))

  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await (await showProjectList(page)).getByTestId("add-project").first().click()
  const picker = page.getByTestId("folder-picker")
  const path = picker.getByTestId("folder-path")
  await path.fill(parent)
  await path.press("Enter")
  await expect(picker.getByTestId("folder-row")).toHaveText([PICKED])
  await picker.getByLabel("Show hidden", { exact: true }).check()
  await expect(picker.getByTestId("folder-row")).toHaveText([HIDDEN, PICKED])
  await picker.getByLabel("Show hidden", { exact: true }).uncheck()
  await picker.getByTestId("folder-row").filter({ hasText: PICKED }).click()
  await expect(path).toHaveValue(join(shown, PICKED))
  await picker.getByTestId("folder-pick").click()

  await expect(picker).toHaveCount(0)
  await expect(page.getByTestId("project").filter({ hasText: PICKED })).toHaveAttribute("data-active", "true")
  await expect(page.getByTestId("scope-label").filter({ visible: true })).toHaveText(PICKED)
  await page.getByTestId("scope-graph").click()
  await expect(page.getByRole("menu").getByRole("status")).toBeVisible()
  await expect(page.getByTestId("graph-worktree")).toHaveCount(0)
  await page.keyboard.press("Escape")
  await expect(page.getByTestId("scope-graph")).toBeFocused()
  expect(errors).toEqual([])
})

test("the folder browser creates a typed path or a new folder, makes it a repository when asked, and opens a listed project without adding it", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "the folder browser is the same dialog on a phone")
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const parent = join(runtime.project, `created-${info.project.name}`)
  await mkdir(parent)
  const shown = await realpath(parent)
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))

  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  const addProject = async () => (await showProjectList(page)).getByTestId("add-project").first().click()
  await addProject()
  const picker = page.getByTestId("folder-picker")
  const path = picker.getByTestId("folder-path")
  const typed = join(parent, NESTED, INNER)
  await path.fill(typed)
  await path.press("Enter")
  await expect(picker.getByTestId("folder-missing")).toContainText(typed)
  await expect(picker.getByLabel(INIT_GIT)).toBeChecked()
  await expect(picker.getByTestId("folder-pick")).toHaveText(`${CREATE_AND} ${ADD.toLowerCase()} ${INNER}`)
  await picker.getByTestId("folder-pick").click()

  await expect(picker).toHaveCount(0)
  await expect(page.getByTestId("scope-label").filter({ visible: true })).toHaveText(onBranch(INNER))
  await expect(stat(join(shown, NESTED, INNER, ".git"))).resolves.toBeTruthy()

  await addProject()
  await path.fill(parent)
  await path.press("Enter")
  await expect(picker.getByTestId("folder-row")).toHaveText([NESTED])
  await picker.getByTestId("folder-new").click()
  await picker.getByTestId("folder-name").fill(MADE)
  await picker.getByTestId("folder-name").press("Enter")
  await expect(path).toHaveValue(join(shown, MADE))
  await picker.getByLabel(INIT_GIT).uncheck()
  await picker.getByTestId("folder-pick").click()

  await expect(picker).toHaveCount(0)
  await expect(page.getByTestId("scope-label").filter({ visible: true })).toHaveText(MADE)
  await expect(stat(join(shown, MADE, ".git"))).rejects.toThrow()

  await addProject()
  await path.fill(join(parent, NESTED))
  await path.press("Enter")
  await expect(picker.getByTestId("folder-project")).toHaveText([PROJECT_BADGE])
  const adds: string[] = []
  page.on("request", (request) => request.method() === "POST" && request.url().endsWith("/projects") && adds.push(request.url()))
  await picker.getByRole("button", { name: `${OPEN} ${INNER}` }).click()

  await expect(picker).toHaveCount(0)
  await expect(page.getByTestId("scope-label").filter({ visible: true })).toHaveText(onBranch(INNER))
  expect(adds).toEqual([])
  expect(errors).toEqual([])
})
