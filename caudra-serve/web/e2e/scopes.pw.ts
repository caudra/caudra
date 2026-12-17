import { expect, test, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { SMOKE_PROMPT, SMOKE_REPLY } from "./model"
import { appAction } from "./menus"
import { startSession } from "./actions"
import { expectTabCount } from "./tabs"

const exec = promisify(execFile)
const FILE = "notes.txt"
const SEARCH_WORD = "heliotrope"

async function repository(root: string, env: NodeJS.ProcessEnv) {
  await mkdir(root)
  await writeFile(join(root, FILE), "Kept in its scope.\n")
  const git = (...args: string[]) => exec("git", args, { cwd: root, env })
  await git("init", "-b", "main")
  await git("config", "user.name", "Scopes test")
  await git("config", "user.email", "scopes@example.invalid")
  await git("config", "commit.gpgsign", "false")
  await git("add", ".")
  await git("commit", "-m", "test: scope fixture")
}

/** Sends `prompt` in the chat of the session the address names, and waits for the reply. */
async function chat(page: Page, prompt: string) {
  await expect(page).toHaveURL(/\/sessions\//)
  const shown = page.locator(`[data-testid="chat"][data-session-id="${new URL(page.url()).pathname.split("/").at(-1)}"]`)
  const input = shown.getByTestId("prompt")
  await input.fill(prompt)
  await input.press("Enter")
  await expect(shown.getByText(SMOKE_REPLY, { exact: true })).toBeVisible({ timeout: 40_000 })
  await expect(shown).toHaveAttribute("data-busy", "false")
}

test("each project keeps its own tabs, and a session found elsewhere switches to its project", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "this journey uses the desktop sidebar and tabs")
  test.setTimeout(150_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const [first, second] = ["scope-a", "scope-b"].map((name) => `${name}-${info.project.name}`)
  await repository(join(runtime.project, first!), runtime.env)
  await repository(join(runtime.project, second!), runtime.env)
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))

  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, join(runtime.project, second!))
  await chat(page, `${SMOKE_PROMPT} ${SEARCH_WORD}`)
  const found = new URL(page.url()).pathname

  await page.getByTestId("sidebar-buttons").getByRole("button", { name: "New session", exact: true }).click()
  expect(await startSession(page, join(runtime.project, first!))).not.toBe(found)
  await chat(page, SMOKE_PROMPT)

  const tree = page.getByTestId("scope-projects")
  const project = (name: string) => tree.getByTestId("project").filter({ hasText: name })
  const pick = async (name: string) => {
    await project(name).click()
    await expect(project(name)).toHaveAttribute("aria-current", "true")
    await expect(page.getByTestId("scope-label").filter({ visible: true })).toContainText(name)
  }
  const editor = page.getByRole("textbox", { name: `Editor for ${FILE}`, exact: true })

  await pick(first!)
  await page.getByTestId("scope-overview").click()
  await expect(page.getByTestId("home-tab").filter({ visible: true })).toHaveAttribute("aria-selected", "true")
  await page.goto("/?panel=files")
  await page.getByRole("tree", { name: "Worktree files" }).getByRole("treeitem", { name: FILE, exact: true }).click()
  await expect(editor).toBeVisible()
  await pick(first!)
  await expect(editor).toBeVisible()
  await pick(second!)
  await expect(editor).toHaveCount(0)
  await pick(first!)
  await expect(editor).toBeVisible()

  await appAction(page, "Search everything")
  const palette = page.getByRole("dialog", { name: "Go to anything", exact: true })
  await palette.getByRole("combobox").fill(SEARCH_WORD)
  await palette.getByRole("group", { name: "In messages", exact: true }).getByRole("option").first().click()

  await expect(page).toHaveURL((url) => url.pathname === found)
  await expect(page.getByTestId("scope-label").filter({ visible: true })).toContainText(second!)
  await expect(editor).toHaveCount(0)
  const item = tree.getByTestId("project-item").filter({ has: page.getByTestId("project").filter({ hasText: second! }) })
  await item.getByTestId("main-checkout").getByRole("button").click()
  await item.getByTestId("fold-project").click()
  await expect(project(second!)).toHaveAttribute("aria-current", "location")
  await expect(page.getByTestId("scope-new-chat")).toBeVisible()
  await page.getByTestId("scope-graph").click()
  await page.getByTestId("scope-graph").click()
  await expectTabCount(page, scope => scope.getByTestId("graph-tab"), 1)
  expect(errors).toEqual([])
})
