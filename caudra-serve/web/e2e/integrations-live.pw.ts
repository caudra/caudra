import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"
import { hideSidebarSheet, openSettings } from "./settings"

/** The private repository the live run writes to, `owner/name`. Unset, the spec skips. */
const LIVE_REPO = process.env.CAUDRA_E2E_GITHUB_LIVE_REPO
const HOST = "github.com"
const SEEDED_HEAD = "origin/feature"
const SEEDED_BASE = "origin/main"
const MAIN = "src/main.rs"
const STATUS_CONTEXT = "smoke/run"
const ISSUE_TITLE = "Greeting should be configurable"
const LINE_COMMENT = "Say goodbye only after the greeting."
const REPLY = "It does, the farewell runs last."
const COMMENT = "Live smoke test conversation comment."
const REVIEW = "Live smoke test review."
const SELF_APPROVAL = /own pull request/i
const LIVE_TIMEOUT_MS = 600_000
const GITHUB_TIMEOUT_MS = 60_000
const TOKEN_REFUSED = "Could not enter the GitHub token"

const exec = promisify(execFile)

test.skip(!LIVE_REPO, "Set CAUDRA_E2E_GITHUB_LIVE_REPO to an owner/name repository to run the live GitHub test")
test.use({ trace: "off", video: "off" })

/** Runs with this machine's own `gh` login, never the isolated server's environment. */
async function gh(...args: string[]) {
  return (await exec("gh", args, { env: process.env, maxBuffer: 16 * 1024 * 1024 })).stdout.trim()
}

async function liveWorktree(stamp: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, `live-${stamp}`)
  const base = `smoke-${stamp}-base`
  const head = `smoke-${stamp}`
  const credentials = ["-c", "credential.helper=", "-c", "credential.helper=!gh auth git-credential"]
  const env = { ...process.env, GIT_AUTHOR_NAME: "Caudra smoke", GIT_AUTHOR_EMAIL: "smoke@example.invalid", GIT_COMMITTER_NAME: "Caudra smoke", GIT_COMMITTER_EMAIL: "smoke@example.invalid" }
  await exec("git", [...credentials, "clone", "-q", `https://${HOST}/${LIVE_REPO}.git`, root], { env })
  const git = async (...args: string[]) => (await exec("git", args, { cwd: root, env })).stdout.trim()
  await git("config", "commit.gpgsign", "false")
  await git("branch", base, SEEDED_BASE)
  await git("switch", "-q", "-c", head, SEEDED_HEAD)
  await writeFile(join(root, "run.txt"), `Smoke run ${stamp}\n`)
  await git("add", "run.txt")
  await git("commit", "-q", "-m", `Record smoke run ${stamp}`)
  await git(...credentials, "push", "-q", "-u", "origin", base, head)
  const sha = await git("rev-parse", "HEAD")
  await gh("api", "-X", "POST", `repos/${LIVE_REPO}/statuses/${sha}`, "-f", "state=success", "-f", `context=${STATUS_CONTEXT}`, "-f", "description=Live smoke run")
  const removeBranches = () => git(...credentials, "push", "-q", "origin", "--delete", base, head).then(() => undefined, () => undefined)
  return { runtime, root, base, head, removeBranches }
}

async function signIn(page: Page, runtime: { binary: string; env: Record<string, string>; project: string }, cwd: string) {
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow").filter({ visible: true })).toBeVisible()
  if (!await page.getByTestId("cwd").filter({ visible: true }).isVisible()) await page.getByText("Advanced directory", { exact: true }).filter({ visible: true }).click()
  await page.getByTestId("cwd").filter({ visible: true }).fill(cwd)
  await page.getByTestId("new-session").filter({ visible: true }).click()
  await expect(page.getByTestId("prompt").filter({ visible: true })).toBeVisible()
  return new URL(page.url()).pathname
}

async function write(page: Page, path: string | RegExp, method: string, status: number, action: () => Promise<unknown>) {
  const [result] = await Promise.all([
    page.waitForResponse(response => {
      const pathname = new URL(response.url()).pathname
      return (typeof path === "string" ? pathname === path : path.test(pathname)) && response.request().method() === method
    }, { timeout: GITHUB_TIMEOUT_MS }),
    action(),
  ])
  expect(result.status(), `${method} ${result.url()}`).toBe(status)
  return result
}

async function connect(page: Page) {
  const token = await gh("auth", "token", "--hostname", HOST)
  await openSettings(page)
  await page.getByTestId("open-integrations").click()
  const settings = page.getByRole("dialog", { name: "Integrations", exact: true })
  const service = settings.locator("section").filter({ has: page.getByRole("heading", { name: "GitHub", exact: true }) })
  await service.getByRole("radio", { name: "Token", exact: true }).check()
  try {
    await service.locator('input[type="password"]').fill(token)
  } catch {
    throw new Error(TOKEN_REFUSED)
  }
  await write(page, "/api/integrations/connections", "POST", 201, () => service.getByRole("button", { name: "Connect", exact: true }).click())
  await expect(service.getByText("connected", { exact: true })).toBeVisible()
  await settings.getByRole("button", { name: "Close", exact: true }).click()
  await hideSidebarSheet(page)
}

test("creates, reviews and merges a pull request on a live GitHub repository", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "One live run per invocation")
  test.setTimeout(LIVE_TIMEOUT_MS)
  const stamp = new Date().toISOString().replace(/\D/g, "").slice(0, 14)
  const { runtime, root, base, removeBranches } = await liveWorktree(stamp)
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  try {
    const session = await signIn(page, runtime, root)
    await connect(page)

    await page.goto(`${session}?panel=changes`)
    await page.getByRole("button", { name: "Create pull request", exact: true }).filter({ visible: true }).click()
    const form = page.getByRole("dialog", { name: "Create pull request", exact: true })
    await form.getByLabel("Base branch", { exact: true }).fill(base)
    const title = `Smoke run ${stamp}`
    await form.getByLabel("Title", { exact: true }).fill(title)
    const created = await write(page, "/api/integrations/change-requests", "POST", 201, () => form.getByRole("button", { name: "Create pull request", exact: true }).click())
    const { number } = await created.json() as { number: number }
    const api = `/api/integrations/change-requests/${number}`
    const name = `#${number} ${title}`
    await expect(page.getByRole("tab", { name, exact: true }).filter({ visible: true })).toHaveAttribute("aria-selected", "true", { timeout: GITHUB_TIMEOUT_MS })

    await page.goto(`${session}?panel=changes`)
    const chip = page.getByRole("button", { name: new RegExp(`^#${number} `) }).filter({ visible: true })
    await expect(chip).toBeVisible({ timeout: GITHUB_TIMEOUT_MS })
    await chip.click()
    await expect(page.getByRole("heading", { name, exact: true }).filter({ visible: true })).toBeVisible({ timeout: GITHUB_TIMEOUT_MS })

    const section = (label: string) => page.getByRole("navigation", { name: "Pull request sections" }).filter({ visible: true }).getByRole("button", { name: label, exact: true })
    await section("Checks").click()
    await expect(page.getByText(STATUS_CONTEXT, { exact: true }).filter({ visible: true })).toBeVisible({ timeout: GITHUB_TIMEOUT_MS })

    await section("Files").click()
    const file = (pattern: RegExp) => page.getByRole("button", { name: pattern }).filter({ visible: true })
    await expect(file(/^src\/main\.rs modified/)).toBeVisible({ timeout: GITHUB_TIMEOUT_MS })
    await expect(file(/^src\/farewell\.rs added/)).toBeVisible()
    await expect(file(/^NOTES\.txt → docs-notes\.txt renamed/)).toBeVisible()
    await expect(file(/^logo\.bin added/)).toBeVisible()
    await file(/^src\/main\.rs modified/).click()
    const diff = page.getByRole("region", { name: `Diff for ${MAIN}`, exact: true }).filter({ visible: true })
    await expect(diff).toBeVisible({ timeout: GITHUB_TIMEOUT_MS })
    await diff.getByRole("button", { name: "Comment on line 5 (new side)", exact: true }).click()
    const draft = diff.locator('[data-line-widget="draft-editor"][data-side="new"][data-line="5"]')
    await draft.getByLabel("Comment", { exact: true }).fill(LINE_COMMENT)
    await draft.getByRole("button", { name: "Add draft comment", exact: true }).click()
    await expect(diff.locator("[data-draft-id]")).toContainText(LINE_COMMENT)

    await section("Conversation").click()
    await page.getByLabel("Conversation comment", { exact: true }).filter({ visible: true }).fill(COMMENT)
    await write(page, `${api}/comments`, "POST", 201, () => page.getByRole("button", { name: "Post comment", exact: true }).filter({ visible: true }).click())
    const verdict = page.getByLabel("Verdict", { exact: true }).filter({ visible: true })
    const submit = page.getByRole("button", { name: "Submit review", exact: true }).filter({ visible: true })
    await verdict.selectOption("approve")
    await page.getByLabel("Review summary", { exact: true }).filter({ visible: true }).fill(REVIEW)
    await write(page, `${api}/reviews`, "POST", 422, () => submit.click())
    await expect(page.getByRole("alert").filter({ visible: true }).filter({ hasText: SELF_APPROVAL })).toBeVisible()
    await verdict.selectOption("comment")
    await write(page, `${api}/reviews`, "POST", 201, () => submit.click())

    await section("Files").click()
    await file(/^src\/main\.rs modified/).click()
    const thread = diff.locator('[data-side="new"][data-line="5"] details[data-thread-id]').filter({ hasText: LINE_COMMENT })
    await expect(thread).toBeVisible({ timeout: GITHUB_TIMEOUT_MS })
    await thread.getByLabel("Reply to thread", { exact: true }).fill(REPLY)
    await write(page, /\/threads\/[^/]+\/replies$/, "POST", 201, () => thread.getByRole("button", { name: "Reply", exact: true }).click())
    await expect(thread).toContainText(REPLY, { timeout: GITHUB_TIMEOUT_MS })
    await write(page, /\/threads\/[^/]+\/resolved$/, "PUT", 204, () => thread.getByRole("button", { name: "Resolve thread", exact: true }).click())
    await expect(thread.locator("summary")).toContainText("Resolved", { timeout: GITHUB_TIMEOUT_MS })
    await write(page, /\/threads\/[^/]+\/resolved$/, "PUT", 204, () => thread.getByRole("button", { name: "Unresolve thread", exact: true }).click())
    await expect(thread.locator("summary")).toContainText("Unresolved", { timeout: GITHUB_TIMEOUT_MS })

    await section("Conversation").click()
    const button = (label: string) => page.getByRole("button", { name: label, exact: true }).filter({ visible: true })
    await write(page, `${api}/state`, "PUT", 204, () => button("Convert to draft").click())
    await expect(button("Ready for review")).toBeVisible({ timeout: GITHUB_TIMEOUT_MS })
    await write(page, `${api}/state`, "PUT", 204, () => button("Ready for review").click())
    await expect(button("Convert to draft")).toBeVisible({ timeout: GITHUB_TIMEOUT_MS })
    await button("Close pull request").click()
    await write(page, `${api}/state`, "PUT", 204, () => button("Confirm close?").click())
    await write(page, `${api}/state`, "PUT", 204, () => button("Reopen pull request").click({ timeout: GITHUB_TIMEOUT_MS }))
    await page.getByLabel("Merge method", { exact: true }).filter({ visible: true }).selectOption("squash", { timeout: GITHUB_TIMEOUT_MS })
    await button("Merge options").click()
    await page.getByRole("menuitem", { name: "Merge now", exact: true }).click()
    const confirmation = page.getByRole("alertdialog", { name: "Merge pull request?", exact: true })
    await confirmation.getByRole("button", { name: "Merge", exact: true }).click()
    await write(page, `${api}/merge`, "POST", 204, () => confirmation.getByRole("button", { name: "Confirm merge?", exact: true }).click())
    await expect(page.getByText("merged", { exact: false }).filter({ visible: true }).first()).toBeVisible({ timeout: GITHUB_TIMEOUT_MS })
    expect(JSON.parse(await gh("api", `repos/${LIVE_REPO}/pulls/${number}`, "--jq", "{merged: .merged}"))).toEqual({ merged: true })

    await page.goto(`${session}?panel=changes`)
    await page.getByRole("button", { name: "Find an issue", exact: true }).filter({ visible: true }).click()
    const picker = page.getByRole("dialog", { name: "Find an issue", exact: true })
    const issue = picker.getByRole("option", { name: new RegExp(ISSUE_TITLE) })
    await issue.click({ timeout: GITHUB_TIMEOUT_MS })
    await expect(picker.getByRole("heading", { name: new RegExp(ISSUE_TITLE) })).toBeVisible({ timeout: GITHUB_TIMEOUT_MS })
    await picker.getByRole("button", { name: "Add to chat", exact: true }).click()
    await expect(picker).not.toBeVisible()
    await page.getByRole("button", { name: "Open chat", exact: true }).click()
    await expect(page.getByTestId("attachment-chip").filter({ visible: true })).toContainText("#1")
  } finally {
    await removeBranches()
    expect(errors).toEqual([])
  }
})
