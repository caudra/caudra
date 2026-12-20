import { test, expect } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { SMOKE_PROMPT, SMOKE_REPLY } from "./model"
import { expectSessionsTab, openPlacePicker, showProjectsTab, startSession } from "./actions"

const COMMIT = "test: cursor fixture"
const FILE = "README.md"
const POINTER = "pointer"
const ARROW = "default"
const REFUSED = "not-allowed"
const TERMINAL_TEXT = "text"
const SET_POINTER = `printf '\\033]22;${POINTER}\\033\\\\'`
const RESET_POINTER = "printf '\\033]22;\\033\\\\'"
const exec = promisify(execFile)

test("controls and menu items show a hand, list rows an arrow, disabled actions refuse, and a program sets the terminal's pointer", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "a mouse pointer needs a desktop viewport")
  test.setTimeout(120_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const name = `cursor-${info.project.name}`
  const root = join(runtime.project, name)
  const git = (...args: string[]) => exec("git", args, { cwd: root, env: runtime.env })
  await mkdir(root, { recursive: true })
  await writeFile(join(root, "fixture.txt"), "Hello from the cursor fixture.\n")
  await writeFile(join(root, FILE), "# Cursor fixture\n")
  await git("init", "-b", "main")
  await git("config", "user.name", "Cursor test")
  await git("config", "user.email", "cursor@example.invalid")
  await git("config", "commit.gpgsign", "false")
  await git("add", ".")
  await git("commit", "-m", COMMIT)
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))

  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  const chip = page.getByTestId("place-chip")
  await expect(chip).toHaveCSS("cursor", POINTER)
  await openPlacePicker(chip)
  await expect(page.getByRole("button", { name: "Browse folders…" })).toHaveCSS("cursor", POINTER)
  await startSession(page, root)
  const input = page.getByTestId("prompt")
  await expect(input).toBeVisible()
  const session = new URL(page.url()).pathname
  const id = session.split("/").at(-1)!
  await input.fill(SMOKE_PROMPT)
  await input.press("Enter")
  await expect(page.getByText(SMOKE_REPLY, { exact: true })).toBeVisible()
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")

  const project = (await showProjectsTab(page)).getByTestId("project").filter({ hasText: name, visible: true })
  await expect(project).toHaveCSS("cursor", POINTER)
  await project.click()
  await expectSessionsTab(page)
  const row = page.locator(`[data-testid="session-row"][data-session-id="${id}"]`).filter({ visible: true })
  await expect(row).toHaveCSS("cursor", POINTER)
  await row.locator("..").getByRole("button", { name: /^Actions for / }).click()
  await expect(page.getByRole("menuitem").filter({ visible: true }).first()).toHaveCSS("cursor", POINTER)
  await page.keyboard.press("Escape")

  await page.goto(`${session}?panel=changes`)
  const commit = page.getByRole("tree", { name: "Commit graph" }).getByRole("treeitem", { name: COMMIT, exact: true })
  await expect(commit).toHaveCSS("cursor", ARROW)
  await page.getByRole("button", { name: "More commit actions", exact: true }).click()
  await expect(page.getByRole("menuitem", { disabled: false }).filter({ visible: true }).first()).toHaveCSS("cursor", POINTER)
  await page.keyboard.press("Escape")

  await page.goto(`${session}?panel=files`)
  const file = page.getByRole("tree", { name: "Worktree files" }).getByRole("treeitem", { name: FILE, exact: true })
  await expect(file).toHaveCSS("cursor", ARROW)
  await file.click()
  await page.getByRole("button", { name: "Files menu" }).click()
  await page.getByRole("menuitem", { name: "Open editors" }).click()
  const saveAll = page.getByRole("button", { name: "Save all", exact: true })
  await expect(saveAll).toBeDisabled()
  await expect(saveAll).toHaveCSS("cursor", REFUSED)
  await page.keyboard.press("Escape")

  await page.getByRole("button", { name: "New tab", exact: true }).click()
  await page.getByTestId("new-terminal").click()
  await expect(page.locator(".xterm-helper-textarea")).toBeFocused()
  const screen = page.locator(".xterm-screen").filter({ visible: true })
  await expect(screen).toHaveCSS("cursor", TERMINAL_TEXT)
  await page.keyboard.type(SET_POINTER)
  await page.keyboard.press("Enter")
  await expect(screen).toHaveCSS("cursor", POINTER)
  await page.keyboard.type(RESET_POINTER)
  await page.keyboard.press("Enter")
  await expect(screen).toHaveCSS("cursor", TERMINAL_TEXT)
  await page.getByTestId("close-terminal").click()
  await expect(page.getByTestId("terminal-tab")).toHaveCount(0)
  expect(errors).toEqual([])
})
