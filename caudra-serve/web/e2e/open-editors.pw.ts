import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"
import { startSession } from "./actions"

const FIRST = "first.ts"
const SECOND = "second.ts"
const EDITED = "export const edited = true"
const DISK_TIMEOUT = 20_000
const exec = promisify(execFile)

async function openSession(page: Page, name: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, name)
  const git = (...args: string[]) => exec("git", args, { cwd: root, env: runtime.env })
  await mkdir(root, { recursive: true })
  await writeFile(join(root, FIRST), "export const first = 1\n")
  await writeFile(join(root, SECOND), "export const second = 2\n")
  await git("init", "-q", "-b", name)
  await git("config", "user.name", "Open editors test")
  await git("config", "user.email", "open-editors@example.invalid")
  await git("config", "commit.gpgsign", "false")
  await git("add", ".")
  await git("commit", "-q", "-m", "test: fixture")
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, root)
  return { session: new URL(page.url()).pathname, root }
}

test("Open Editors lists the open files, marks an edited one, and saves it", async ({ page }, info) => {
  test.setTimeout(120_000)
  const phone = info.project.name === "phone"
  const { session, root } = await openSession(page, `open-editors-${info.project.name}`)
  const showFiles = async () => { if (phone) await page.getByRole("navigation", { name: "Workspace", exact: true }).getByRole("button", { name: "Files", exact: true }).click() }
  const files = page.getByTestId("workbench-files").filter({ visible: true })
  const tree = files.getByRole("tree", { name: "Worktree files", exact: true })
  const menu = files.getByRole("button", { name: "Files menu" })
  const dialog = page.getByRole("dialog", { name: /^Open editors/ })
  const list = async () => {
    await menu.click()
    await page.getByRole("menuitem", { name: /^Open editors/ }).click()
    await expect(dialog).toBeVisible()
  }

  await page.goto(`${session}?panel=files`)
  await expect(menu).toBeVisible()
  await expect(files.getByRole("button", { name: /^Open Editors/i })).toHaveCount(0)
  await list()
  await expect(dialog.getByText("No open editors.", { exact: true })).toBeVisible()
  await page.keyboard.press("Escape")
  await expect(menu).toBeFocused()

  await tree.getByRole("treeitem", { name: FIRST, exact: true }).click()
  await page.locator(`[data-testid="file-tab"][data-path="${FIRST}"]`).filter({ visible: true }).dblclick()
  await showFiles()
  await tree.getByRole("treeitem", { name: SECOND, exact: true }).click()
  const editor = page.getByRole("textbox", { name: `Editor for ${SECOND}`, exact: true })
  await expect(editor).toContainText("second")
  await editor.press("Control+a")
  await page.keyboard.type(EDITED)

  await showFiles()
  await list()
  const editors = dialog.getByRole("listbox", { name: "Open editors", exact: true })
  await expect(editors.getByRole("option")).toHaveText([FIRST, SECOND])
  await expect(editors.getByRole("option", { name: SECOND }).getByRole("img", { name: "Unsaved changes", exact: true })).toBeVisible()
  await expect(dialog).toContainText("1 unsaved")
  await editors.getByRole("option", { name: FIRST }).click()
  await expect(page.getByRole("textbox", { name: `Editor for ${FIRST}` })).toBeVisible()
  await showFiles()
  await menu.click()
  await page.getByRole("menuitem", { name: "Save all", exact: true }).click()
  await expect.poll(() => readFile(join(root, SECOND), "utf8"), { timeout: DISK_TIMEOUT }).toBe(EDITED)
  await list()
  await expect(dialog).not.toContainText("unsaved")
  await dialog.getByRole("button", { name: "Close saved", exact: true }).click()
  await expect(dialog.getByText("No open editors.", { exact: true })).toBeVisible()
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-open-editors.png`), animations: "disabled" })
})
