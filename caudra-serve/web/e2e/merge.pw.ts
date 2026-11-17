import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { expectTabCount } from "./tabs"

const GIT_TIMEOUT = 20_000
const CONFLICTED = "notes.txt"
const DELETED = "gone.txt"
const BASE = "a\nb\nc\nd\ne\nf\ng\n"
const CURRENT = "a\nB main\nc\nD main\ne\nF main\ng\n"
const INCOMING = "a\nB topic\nc\nD topic\ne\nF topic\ng\n"
const TYPED = " by hand"
const RESOLVED = `a\nB topic\nc\nD main\ne\nf${TYPED}\ng\n`
const exec = promisify(execFile)
const row = (path: string) => new RegExp(`^Git status \\S+ ${path.replace(".", "\\.")}$`)

/** A merge of `topic` into `main` stopped on a text conflict in three places and a file `topic` deleted that `main` changed. */
async function fixture(name: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, name)
  const env = { ...runtime.env, GIT_AUTHOR_NAME: "Ada Lovelace", GIT_AUTHOR_EMAIL: "ada@example.invalid", GIT_COMMITTER_NAME: "Ada Lovelace", GIT_COMMITTER_EMAIL: "ada@example.invalid" }
  const git = async (...args: string[]) => (await exec("git", args, { cwd: root, env })).stdout.trim()
  const commit = async (message: string, files: Record<string, string>, removed: string[] = []) => {
    for (const [file, text] of Object.entries(files)) await writeFile(join(root, file), text)
    if (removed.length) await git("rm", "-q", ...removed)
    await git("add", ".")
    await git("commit", "-q", "-m", message)
  }
  await mkdir(root, { recursive: true })
  await git("init", "-q", "-b", "main")
  await git("config", "commit.gpgsign", "false")
  await commit("Base", { [CONFLICTED]: BASE, [DELETED]: "x\n" })
  await git("switch", "-q", "-c", "topic")
  await commit("Topic", { [CONFLICTED]: INCOMING }, [DELETED])
  await git("switch", "-q", "main")
  await commit("Main", { [CONFLICTED]: CURRENT, [DELETED]: "x changed\n" })
  await exec("git", ["merge", "topic"], { cwd: root, env }).catch(() => undefined)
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

test("the merge editor accepts incoming, current and a hand edit, completes the merge, and a delete/modify conflict picks a side", async ({ page }, info) => {
  test.setTimeout(120_000)
  const { runtime, root, git } = await fixture(`merge-${info.project.name}`)
  expect(await git("diff", "--name-only", "--diff-filter=U")).toBe(`${DELETED}\n${CONFLICTED}`)
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  const session = await signIn(page, runtime, root)
  await page.goto(`${session}?panel=changes`)

  const conflicts = page.getByRole("region", { name: "Merge Changes", exact: true })
  await conflicts.getByRole("button", { name: row(CONFLICTED) }).click()
  await expect(page.getByTestId("merge-tab")).toHaveAttribute("aria-selected", "true")
  const remaining = page.getByTestId("merge-remaining")
  await expect(remaining).toHaveText("3 conflicts remaining")
  await expect(page.getByRole("region", { name: "Incoming", exact: true })).toContainText("topic")
  await expect(page.getByRole("region", { name: "Current", exact: true })).toContainText("main")

  const conflict = (pane: string, number: number) => page.getByRole("region", { name: pane, exact: true }).getByRole("group", { name: `Conflict ${number}`, exact: true })
  await conflict("Incoming", 1).getByRole("button", { name: "Accept Incoming", exact: true }).click()
  await expect(remaining).toHaveText("2 conflicts remaining")
  await conflict("Current", 2).getByRole("button", { name: "Accept Current", exact: true }).click()
  await expect(remaining).toHaveText("1 conflict remaining")
  await expect(conflict("Result", 1)).toContainText("Accepted Incoming")
  await expect(conflict("Result", 2)).toContainText("Accepted Current")

  await page.getByRole("button", { name: "Next conflict", exact: true }).click()
  if (info.project.use.hasTouch) await page.getByRole("region", { name: "Result", exact: true }).getByRole("textbox").focus()
  await page.keyboard.press("End")
  await page.keyboard.type(TYPED)
  await expect(remaining).toHaveText("No conflicts remaining")
  await expect(conflict("Result", 3)).toContainText("Manually edited")

  await page.getByRole("button", { name: "Complete Merge", exact: true }).click()
  await expectTabCount(page, (scope) => scope.getByTestId("merge-tab"), 0)
  await expect.poll(() => git("diff", "--name-only", "--diff-filter=U"), { timeout: GIT_TIMEOUT }).toBe(DELETED)
  expect(await readFile(join(root, CONFLICTED), "utf8")).toBe(RESOLVED)
  expect(await git("diff", "--cached", "--name-only")).toContain(CONFLICTED)

  await page.goto(`${session}?panel=changes`)
  await expect(page.getByRole("region", { name: "Staged Changes", exact: true }).getByRole("button", { name: row(CONFLICTED) })).toBeVisible()
  await conflicts.getByRole("button", { name: row(DELETED) }).click()
  const chooser = page.getByRole("dialog", { name: `Resolve ${DELETED}`, exact: true })
  await expect(chooser).toContainText("Incoming deleted this file")
  await expect(chooser.getByRole("button", { name: "Keep Incoming", exact: true })).toHaveCount(0)
  await chooser.getByRole("button", { name: "Delete File", exact: true }).click()
  await expect(chooser).toHaveCount(0)
  await expect.poll(() => git("status", "--porcelain"), { timeout: GIT_TIMEOUT }).toBe(`D  ${DELETED}\nM  ${CONFLICTED}`)
  await expect(conflicts).toHaveCount(0)
  expect(errors).toEqual([])
})
