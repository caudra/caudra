import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

const FILE = "tracked.ts"
const UNTRACKED = "untracked.ts"
const OLD = "export const value = 1"
const NEXT = "export const value = 2"
const GIT_TIMEOUT = 20_000
const exec = promisify(execFile)

async function fixture(name: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, name)
  const env = { ...runtime.env, GIT_AUTHOR_NAME: "Ada Lovelace", GIT_AUTHOR_EMAIL: "ada@example.invalid", GIT_COMMITTER_NAME: "Ada Lovelace", GIT_COMMITTER_EMAIL: "ada@example.invalid" }
  const git = async (...args: string[]) => (await exec("git", args, { cwd: root, env })).stdout.trim()
  await mkdir(root, { recursive: true })
  await git("init", "-q", "-b", "main")
  await git("config", "commit.gpgsign", "false")
  await writeFile(join(root, FILE), `${OLD}\n`)
  await git("add", FILE)
  await git("commit", "-q", "-m", "Initial")
  await writeFile(join(root, UNTRACKED), `${OLD}\n`)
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
  await page.waitForURL(/\/sessions\/[^/?]+/)
  return new URL(page.url()).pathname
}

test("tracked edits peek, revert, undo and stage without CSP violations", async ({ page }, info) => {
  test.setTimeout(120_000)
  const { runtime, root, git } = await fixture(`editor-changes-${info.project.name}`)
  await page.addInitScript(() => {
    const violations: string[] = []
    Object.assign(window, { cspViolations: violations })
    document.addEventListener("securitypolicyviolation", event => violations.push(`${event.violatedDirective}: ${event.blockedURI}`))
  })
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  const session = await signIn(page, runtime, root)
  await page.goto(`${session}?file=${FILE}`)
  const editor = page.getByRole("textbox", { name: `Editor for ${FILE}`, exact: true })
  await expect(editor).toContainText(OLD)
  await editor.press("ControlOrMeta+Home")
  await editor.press("End")
  await editor.press("Backspace")
  await page.keyboard.type("2")
  const marker = page.getByRole("button", { name: "Show change 1", exact: true }).first()
  await expect(marker).toBeVisible()
  const peek = page.getByRole("group", { name: "Change 1 of 1", exact: true })
  await editor.press("Alt+F3")
  await expect(peek).toBeFocused()
  await page.keyboard.press("Escape")
  await expect(editor).toBeFocused()
  await marker.click()
  await expect(peek.locator(".cm-change-old")).toContainText(OLD)
  await expect(peek.getByRole("button", { name: "Stage", exact: true })).toBeDisabled()
  await peek.getByRole("button", { name: "Revert", exact: true }).click()
  await expect(editor.locator(".cm-line").first()).toHaveText(OLD)
  await editor.press("ControlOrMeta+z")
  await expect(editor.locator(".cm-line").first()).toHaveText(NEXT)
  await editor.press("ControlOrMeta+s")
  await expect.poll(() => readFile(join(root, FILE), "utf8")).toBe(`${NEXT}\n`)
  await marker.click()
  await expect(peek.getByRole("button", { name: "Stage", exact: true })).toBeEnabled()
  await peek.getByRole("button", { name: "Stage", exact: true }).click()
  await expect.poll(() => git("diff", "--cached", "--name-only"), { timeout: GIT_TIMEOUT }).toBe(FILE)
  await expect(page.locator(".cm-change-marker")).toHaveCount(0)
  expect(await git("diff", "--name-only")).toBe("")
  expect(await page.evaluate(() => (window as unknown as { cspViolations: string[] }).cspViolations)).toEqual([])

  await page.goto(`${session}?file=${UNTRACKED}`)
  const untracked = page.getByRole("textbox", { name: `Editor for ${UNTRACKED}`, exact: true })
  await expect(untracked).toContainText(OLD)
  await untracked.press("End")
  await page.keyboard.type(" + 1")
  await untracked.press("ControlOrMeta+s")
  await expect.poll(() => readFile(join(root, UNTRACKED), "utf8")).toContain(" + 1")
  await expect(page.locator(".cm-change-marker")).toHaveCount(0)
  expect(await page.evaluate(() => (window as unknown as { cspViolations: string[] }).cspViolations)).toEqual([])
  expect(errors).toEqual([])
})
