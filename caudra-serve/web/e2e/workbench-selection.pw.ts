import { test, expect } from "@playwright/test"
import { execFile } from "node:child_process"
import { access, mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"
import { startSession } from "./actions"

const DISK_TIMEOUT = 20_000
const FILES = ["a.txt", "b.txt", "c.txt", "d.txt"]
const exec = promisify(execFile)

test("pick several rows of the Files tree with Ctrl and Shift, then delete them together", async ({ page }, info) => {
  test.setTimeout(120_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, `workbench-selection-${info.project.name}`)
  await mkdir(root, { recursive: true })
  for (const name of FILES) await writeFile(join(root, name), `${name}\n`)
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, root)
  await page.goto(`${new URL(page.url()).pathname}?panel=files`)
  const tree = page.getByRole("tree", { name: "Worktree files" })
  const row = (name: string) => tree.getByRole("treeitem", { name, exact: true })
  const picked = tree.getByRole("treeitem", { selected: true })
  const toggle = process.platform === "darwin" ? "Meta" : "Control"
  await expect(row("a.txt")).toBeVisible()

  await row("a.txt").click({ modifiers: [toggle] })
  await row("c.txt").click({ modifiers: [toggle] })
  await expect(picked).toHaveText(["a.txt", "c.txt"])
  await row("d.txt").click({ modifiers: ["Shift"] })
  await expect(picked).toHaveText(["c.txt", "d.txt"])
  await row("d.txt").press("Shift+ArrowUp")
  await row("c.txt").press("Shift+ArrowUp")
  await expect(picked).toHaveText(["b.txt", "c.txt"])
  await row("b.txt").press(`${toggle}+a`)
  await expect(picked).toHaveText(FILES)
  await row("b.txt").press("Escape")
  await expect(picked).toHaveText(["b.txt"])

  await row("d.txt").click({ modifiers: [toggle] })
  await row("d.txt").click({ button: "right" })
  await page.getByRole("menuitem", { name: "Delete…", exact: true }).click()
  const confirm = page.getByRole("dialog", { name: "Delete from disk?", exact: true })
  await expect(confirm).toContainText("2 items will be deleted permanently")
  await confirm.getByRole("button", { name: "Delete", exact: true }).click()

  for (const name of ["b.txt", "d.txt"]) {
    await expect.poll(() => access(join(root, name)).then(() => true, () => false), { timeout: DISK_TIMEOUT }).toBe(false)
    await expect(row(name)).toHaveCount(0)
  }
  await expect(row("a.txt")).toBeVisible()
  await expect(row("c.txt")).toBeVisible()
  expect(errors).toEqual([])
})
