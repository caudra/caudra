import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, utimes, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

const SECTIONS = ["Config", "Plans", "Memories", "Scratch"]
const OLDER = "older-plan.md"
const NEWER = "newer-plan.md"
const WATCHED = "watched-plan.md"
const OLDER_SECONDS = 1_000_000
const NEWER_SECONDS = 2_000_000
const EDITED = "# Edited in the browser"
const CONFIG_AS_TYPED = "Caudra's own config. Saving writes the file exactly as typed. Caudra checks and upgrades it only when it next reads it."
const MOUNTS_KEY = "caudra-mounts"
const DISK_TIMEOUT = 20_000
const exec = promisify(execFile)

async function openSession(page: Page, name: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, name)
  const git = (...args: string[]) => exec("git", args, { cwd: root, env: runtime.env })
  await mkdir(root, { recursive: true })
  await writeFile(join(root, "README.md"), "# Caudra files fixture\n")
  await git("init", "-q", "-b", name)
  await git("config", "user.name", "Caudra files test")
  await git("config", "user.email", "caudra-files@example.invalid")
  await git("config", "commit.gpgsign", "false")
  await git("add", ".")
  await git("commit", "-q", "-m", "test: fixture")
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  if (!await page.getByTestId("cwd").isVisible()) await page.getByText("Advanced directory", { exact: true }).click()
  await page.getByTestId("cwd").fill(root)
  await page.getByTestId("new-session").click()
  await expect(page.getByTestId("prompt")).toBeVisible()
  await page.waitForURL(/\/sessions\/[^/?]+/)
  return new URL(page.url()).pathname
}

test("the Files panel shows Caudra's folders, keeps their split, lists plans newest first, and edits them", async ({ page }, info) => {
  test.setTimeout(120_000)
  const phone = info.project.name === "phone"
  const session = await openSession(page, `caudra-files-${info.project.name}`)
  const showFiles = async () => { if (phone) await page.getByRole("navigation", { name: "Workspace", exact: true }).getByRole("button", { name: "Files", exact: true }).click() }
  const files = page.getByTestId("workbench-files").filter({ visible: true })
  const caudra = files.getByTestId("caudra-files")
  const header = (title: string) => caudra.getByRole("button", { name: new RegExp(`^${title}$`, "i") })

  await page.goto(`${session}?panel=files`)
  await expect(files.getByRole("button", { name: /^Open Editors/i })).toHaveAttribute("aria-expanded", "false")
  await files.getByRole("radio", { name: "Caudra", exact: true }).click()
  for (const title of SECTIONS) await expect(header(title)).toHaveAttribute("aria-expanded", "true")
  await expect(files.getByText("Connecting to file watcher…", { exact: true })).toHaveCount(0)

  const mounts: Record<string, { kind: string; root: string }> = await page.evaluate(key => JSON.parse(localStorage.getItem(key)!), MOUNTS_KEY)
  const plans = Object.values(mounts).find(mount => mount.kind === "plans")!.root
  await writeFile(join(plans, OLDER), "# Older\n")
  await writeFile(join(plans, NEWER), "# Newer\n")
  await utimes(join(plans, OLDER), OLDER_SECONDS, OLDER_SECONDS)
  await utimes(join(plans, NEWER), NEWER_SECONDS, NEWER_SECONDS)
  await header("Plans").hover()
  await header("Plans").locator("xpath=..").getByRole("button", { name: "Refresh", exact: true }).click()
  const planRows = caudra.getByRole("tree", { name: "Plans files", exact: true }).getByRole("treeitem")
  await expect(planRows).toHaveText([NEWER, OLDER])
  await writeFile(join(plans, WATCHED), "# Written by the agent\n")
  await expect(planRows).toHaveText([WATCHED, NEWER, OLDER])

  await header("Memories").click()
  await expect(header("Memories")).toHaveAttribute("aria-expanded", "false")
  await page.goto(`${session}?panel=files`)
  await expect(files.getByRole("radio", { name: "Caudra", exact: true })).toHaveAttribute("aria-checked", "true")
  await expect(header("Memories")).toHaveAttribute("aria-expanded", "false")
  await expect(header("Plans")).toHaveAttribute("aria-expanded", "true")

  await caudra.getByRole("tree", { name: "Config files", exact: true }).getByRole("treeitem", { name: "caudra.toml", exact: true }).click()
  await expect(page.getByTestId("config-banner").filter({ visible: true })).toHaveText(CONFIG_AS_TYPED)

  await showFiles()
  await planRows.filter({ hasText: NEWER }).click()
  await page.getByRole("button", { name: "Source", exact: true }).filter({ visible: true }).click()
  const editor = page.getByRole("textbox", { name: `Editor for ${NEWER}`, exact: true })
  await expect(editor).toContainText("# Newer")
  await expect(page.getByTestId("config-banner").filter({ visible: true })).toHaveCount(0)
  await editor.press("Control+a")
  await page.keyboard.type(EDITED)
  await editor.press("Control+s")
  await expect.poll(() => readFile(join(plans, NEWER), "utf8"), { timeout: DISK_TIMEOUT }).toBe(EDITED)
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-caudra-files.png`), animations: "disabled" })
})
