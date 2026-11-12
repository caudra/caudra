import { expect, test } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { SMOKE_PROMPT, SMOKE_REPLY } from "./model"

const exec = promisify(execFile)
const FILE = "notes.txt"
const BRANCH = "draft"
const CHANGED = "draft.txt"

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
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  if (!(await page.getByTestId("cwd").isVisible())) await page.getByText("Advanced directory", { exact: true }).click()
  await page.getByTestId("cwd").fill(root)
  await page.getByTestId("new-session").click()
  await expect(page.getByTestId("prompt")).toBeVisible()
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

  await page.getByTestId("scope").filter({ visible: true }).click()
  const row = page.getByTestId("project-item").filter({ has: page.getByTestId("project").filter({ hasText: name }) })
  const worktree = row.getByTestId("worktree").filter({ hasText: BRANCH })
  await expect(worktree).toBeVisible()
  await worktree.hover()
  await worktree.getByTestId("remove-worktree").click()
  await row.getByTestId("confirm-remove").click()
  await expect(row.getByTestId("refusal")).toContainText("uncommitted changes")
  await row.getByTestId("refusal-blockers").getByRole("button", { name: CHANGED, exact: true }).click()
  await expect(page.getByRole("tab", { name: new RegExp(CHANGED), selected: true })).toBeVisible()

  await page.getByTestId("scope").filter({ visible: true }).click()
  await row.hover()
  await row.getByTestId("remove-project").click()
  const dialog = page.getByTestId("remove-project-dialog")
  await expect(dialog).toContainText("Terminals (1)")
  await dialog.getByRole("button", { name, exact: true }).click()
  await expect(dialog).toHaveCount(0)
  await expect(page.locator('[data-testid="terminal-tab"][aria-selected="true"]')).toBeVisible()

  await page.getByTestId("scope").filter({ visible: true }).click()
  await row.hover()
  await row.getByTestId("remove-project").click()
  await expect(dialog).toContainText("Sessions to archive (1)")
  await expect(dialog).toContainText("Terminals (1)")
  await expect(dialog).toContainText(`Tabs on this page (2)`)
  await expect(dialog).toContainText(FILE)
  await dialog.getByTestId("confirm-remove-project").click()

  await expect(row).toHaveCount(0)
  await expect(page).toHaveURL((url) => url.pathname === "/")
  await expect(editor).toHaveCount(0)
  await expect(page.locator(".xterm")).toHaveCount(0)
  await page.keyboard.press("Escape")
  await page.getByText("Archived", { exact: true }).click()
  await expect(page.locator(`[data-testid="session-row"][data-session-id="${session.split("/").at(-1)}"]`)).toBeVisible()
  expect(errors).toEqual([])
})
