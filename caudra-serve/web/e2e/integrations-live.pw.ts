import { test, expect as baseExpect, type Page, type TestStepInfo } from "@playwright/test"
import { execFile } from "node:child_process"
import { randomUUID } from "node:crypto"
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
const LIVE_TIMEOUT_MS = 480_000
const GITHUB_TIMEOUT_MS = 60_000
const PROCESS_TIMEOUT_MS = 20_000
const STEP_TIMEOUT_MS = 120_000
const CLEANUP_TIMEOUT_MS = 360_000
const TOKEN_REFUSED = "Could not enter the GitHub token"
const UNMARK_FILE = "mutation($pullRequestId: ID!, $path: String!) { unmarkFileAsViewed(input: {pullRequestId: $pullRequestId, path: $path}) { clientMutationId } }"
const expect = baseExpect.configure({ timeout: GITHUB_TIMEOUT_MS })
const cleanups = new Map<string, () => Promise<string[]>>()
const tracing = new Set<string>()

type Cleanup = { name: string; run: () => Promise<unknown> }
type LiveComment = { id: number; body: string; user: { login: string } }
type LiveReaction = { id: number; content: string; user: { login: string } }
type LiveState = {
  number?: number; reactionAdded: boolean; commentPosted: boolean; addedLabel: string | null; viewed: boolean; titleEdited: boolean
  base: string; head: string; login: string; title: string; commentText: string; editedComment: string
}

const exec = promisify(execFile)

test.skip(!LIVE_REPO, "Set CAUDRA_E2E_GITHUB_LIVE_REPO to an owner/name repository to run the live GitHub test")
test.use({ trace: "off", video: "off", actionTimeout: GITHUB_TIMEOUT_MS, navigationTimeout: GITHUB_TIMEOUT_MS })

test.afterEach(async ({ context }, info) => {
  info.setTimeout(CLEANUP_TIMEOUT_MS)
  let failures: string[] = []
  try { failures = await cleanups.get(info.testId)?.() ?? [] }
  finally {
    cleanups.delete(info.testId)
    if (tracing.delete(info.testId)) {
      if (info.status !== info.expectedStatus || failures.length) {
        const path = info.outputPath("trace.zip")
        await context.tracing.stop({ path })
        await info.attach("trace", { path, contentType: "application/zip" })
      } else await context.tracing.stop()
    }
  }
  expect.soft(failures, "Every cleanup action runs even when an earlier action fails").toEqual([])
})

function liveStep<T>(name: string, action: (step: TestStepInfo) => Promise<T>) {
  return test.step(name, action, { timeout: STEP_TIMEOUT_MS })
}

/** Runs with this machine's own `gh` login, never the isolated server's environment. */
async function gh(...args: string[]) {
  return (await exec("gh", args, { env: process.env, timeout: PROCESS_TIMEOUT_MS, killSignal: "SIGKILL", maxBuffer: 16 * 1024 * 1024 })).stdout.trim()
}

async function list<T>(path: string): Promise<T[]> {
  return (JSON.parse(await gh("api", "--paginate", "--slurp", path)) as T[][]).flat()
}

async function cleanup(actions: Cleanup[]) {
  const failures: string[] = []
  for (const action of actions) {
    try { await action.run() }
    catch (error) { failures.push(`${action.name}: ${error instanceof Error ? error.message : String(error)}`) }
  }
  return failures
}

async function cleanupRun(state: LiveState) {
  let { number } = state
  const { reactionAdded, commentPosted, addedLabel, viewed, titleEdited, base, head, login, title, commentText, editedComment } = state
  return cleanup([
    { name: "Recover the created PR after a partial create response", run: async () => {
      if (number !== undefined) return
      const owner = LIVE_REPO!.split("/")[0]!
      const pulls = await list<{ number: number; user: { login: string }; head: { ref: string }; base: { ref: string } }>(`repos/${LIVE_REPO}/pulls?state=all&head=${encodeURIComponent(`${owner}:${head}`)}&base=${encodeURIComponent(base)}&per_page=100`)
      number = pulls.find(pull => pull.user.login === login && pull.head.ref === head && pull.base.ref === base)?.number
    } },
    { name: "Remove the run reaction", run: async () => {
      if (!number || !reactionAdded) return
      const reactions = await list<LiveReaction>(`repos/${LIVE_REPO}/issues/${number}/reactions?per_page=100`)
      for (const reaction of reactions.filter(reaction => reaction.content === "+1" && reaction.user.login === login)) await gh("api", "-X", "DELETE", `repos/${LIVE_REPO}/issues/${number}/reactions/${reaction.id}`)
    } },
    { name: "Delete the run conversation comment", run: async () => {
      if (!number || !commentPosted) return
      const comments = await list<LiveComment>(`repos/${LIVE_REPO}/issues/${number}/comments?per_page=100`)
      for (const comment of comments.filter(comment => comment.user.login === login && [commentText, editedComment].includes(comment.body))) await gh("api", "-X", "DELETE", `repos/${LIVE_REPO}/issues/comments/${comment.id}`)
    } },
    { name: "Remove only the added label", run: async () => {
      if (!number || !addedLabel) return
      const labels = await list<{ name: string }>(`repos/${LIVE_REPO}/issues/${number}/labels?per_page=100`)
      if (labels.some(label => label.name === addedLabel)) await gh("api", "-X", "DELETE", `repos/${LIVE_REPO}/issues/${number}/labels/${encodeURIComponent(addedLabel)}`)
    } },
    { name: "Unmark the viewed file", run: async () => {
      if (!number || !viewed) return
      const id = await gh("api", `repos/${LIVE_REPO}/pulls/${number}`, "--jq", ".node_id")
      await gh("api", "graphql", "-f", `query=${UNMARK_FILE}`, "-f", `pullRequestId=${id}`, "-f", `path=${MAIN}`)
    } },
    { name: "Restore the original title", run: async () => {
      if (number && titleEdited) await gh("api", "-X", "PATCH", `repos/${LIVE_REPO}/pulls/${number}`, "-f", `title=${title}`)
    } },
    { name: "Close only the run PR", run: async () => {
      if (number && await gh("api", `repos/${LIVE_REPO}/pulls/${number}`, "--jq", ".state") === "open") await gh("api", "-X", "PATCH", `repos/${LIVE_REPO}/pulls/${number}`, "-f", "state=closed")
    } },
    ...[head, base].map(branch => ({ name: `Remove ${branch}`, run: async () => {
      const branches = await list<{ name: string }>(`repos/${LIVE_REPO}/branches?per_page=100`)
      if (branches.some(item => item.name === branch)) await gh("api", "-X", "DELETE", `repos/${LIVE_REPO}/git/refs/heads/${encodeURIComponent(branch)}`)
    } })),
  ])
}

async function liveWorktree(stamp: string, base: string, head: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, `live-${stamp}`)
  const credentials = ["-c", "credential.helper=", "-c", "credential.helper=!gh auth git-credential"]
  const env = { ...process.env, GIT_AUTHOR_NAME: "Caudra smoke", GIT_AUTHOR_EMAIL: "smoke@example.invalid", GIT_COMMITTER_NAME: "Caudra smoke", GIT_COMMITTER_EMAIL: "smoke@example.invalid" }
  await exec("git", [...credentials, "clone", "-q", `https://${HOST}/${LIVE_REPO}.git`, root], { env, timeout: GITHUB_TIMEOUT_MS, killSignal: "SIGKILL" })
  const git = async (...args: string[]) => (await exec("git", args, { cwd: root, env, timeout: PROCESS_TIMEOUT_MS, killSignal: "SIGKILL" })).stdout.trim()
  await git("config", "commit.gpgsign", "false")
  await git("branch", base, SEEDED_BASE)
  await git("switch", "-q", "-c", head, SEEDED_HEAD)
  await writeFile(join(root, "run.txt"), `Smoke run ${stamp}\n`)
  await git("add", "run.txt")
  await git("commit", "-q", "-m", `Record smoke run ${stamp}`)
  await git(...credentials, "push", "-q", "-u", "origin", base, head)
  const sha = await git("rev-parse", "HEAD")
  await gh("api", "-X", "POST", `repos/${LIVE_REPO}/statuses/${sha}`, "-f", "state=success", "-f", `context=${STATUS_CONTEXT}`, "-f", "description=Live smoke run")
  return { runtime, root }
}

async function signIn(page: Page, runtime: { binary: string; env: Record<string, string>; project: string }, cwd: string) {
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project, timeout: PROCESS_TIMEOUT_MS, killSignal: "SIGKILL" })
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

test("creates, edits, reviews, searches and merges its own live pull request", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "One live run per invocation")
  test.setTimeout(LIVE_TIMEOUT_MS)
  expect(await gh("api", `repos/${LIVE_REPO}`, "--jq", ".private"), "The live smoke test only writes to a private repository").toBe("true")
  const stamp = `${new Date().toISOString().replace(/\D/g, "").slice(0, 14)}-${randomUUID().slice(0, 8)}`
  const login = await gh("api", "user", "--jq", ".login")
  const base = `smoke-${stamp}-base`
  const head = `smoke-${stamp}`
  const title = `Smoke run ${stamp}`
  const commentText = `${COMMENT} ${stamp}`
  const editedComment = `${COMMENT} Edited ${stamp}`
  let number: number | undefined
  let reactionAdded = false
  let commentPosted = false
  let addedLabel: string | null = null
  let viewed = false
  let titleEdited = false
  const errors: string[] = []
  cleanups.set(info.testId, () => cleanupRun({ number, reactionAdded, commentPosted, addedLabel, viewed, titleEdited, base, head, login, title, commentText, editedComment }))
  const { runtime, root } = await liveStep("Prepare the isolated run branches", () => liveWorktree(stamp, base, head))
  page.on("pageerror", error => errors.push(error.message))
  try {
    const session = await liveStep("Sign in and connect before recording the trace", async () => {
      const session = await signIn(page, runtime, root)
      await connect(page)
      await page.reload()
      await expect(page.locator('input[type="password"]')).toHaveCount(0)
      await page.context().tracing.start({ screenshots: true, snapshots: true, sources: false })
      tracing.add(info.testId)
      return session
    })

    const { api, name } = await liveStep("Create the isolated pull request", async () => {
      await page.goto(`${session}?panel=changes`)
      await page.getByRole("button", { name: "Create pull request", exact: true }).filter({ visible: true }).click()
      const form = page.getByRole("dialog", { name: "Create pull request", exact: true })
      await form.getByLabel("Base branch", { exact: true }).fill(base)
      await form.getByLabel("Title", { exact: true }).fill(title)
      const created = await write(page, "/api/integrations/change-requests", "POST", 201, () => form.getByRole("button", { name: "Create pull request", exact: true }).click())
      number = (await created.json() as { number: number }).number
      const api = `/api/integrations/change-requests/${number}`
      const name = `#${number} ${title}`
      await expect(page.getByRole("tab", { name, exact: true }).filter({ visible: true })).toHaveAttribute("aria-selected", "true", { timeout: GITHUB_TIMEOUT_MS })
      return { api, name }
    })

    await liveStep("Open the run PR from its branch chip", async () => {
      await page.goto(`${session}?panel=changes`)
      const chip = page.getByRole("button", { name: new RegExp(`^#${number} `) }).filter({ visible: true })
      await expect(chip).toBeVisible({ timeout: GITHUB_TIMEOUT_MS })
      await chip.click()
      await expect(page.getByRole("heading", { name, exact: true }).filter({ visible: true })).toBeVisible({ timeout: GITHUB_TIMEOUT_MS })
    })

    await liveStep("Add and remove a description thumbs-up reaction", async () => {
      const reactions = await list<LiveReaction>(`repos/${LIVE_REPO}/issues/${number}/reactions?per_page=100`)
      expect(reactions.some(reaction => reaction.content === "+1" && reaction.user.login === login)).toBe(false)
      const count = reactions.filter(reaction => reaction.content === "+1").length
      reactionAdded = true
      await page.getByRole("button", { name: "Add a reaction", exact: true }).filter({ visible: true }).first().click()
      const response = await write(page, `${api}/reactions`, "PUT", 204, () => page.getByRole("button", { name: "Thumbs up", exact: true }).click())
      expect(response.request().postDataJSON()).toEqual({ subject: null, reaction: "thumbs_up", on: true })
      const reaction = page.getByRole("button", { name: `Thumbs up, ${count + 1}`, exact: true }).filter({ visible: true }).first()
      await expect(reaction).toHaveAttribute("aria-pressed", "true")
      await write(page, `${api}/reactions`, "PUT", 204, () => reaction.click())
      if (count) await expect(page.getByRole("button", { name: `Thumbs up, ${count}`, exact: true }).filter({ visible: true }).first()).toHaveAttribute("aria-pressed", "false")
      else await expect(reaction).toHaveCount(0)
      reactionAdded = false
    })

    await liveStep("Edit and restore the title", async () => {
      titleEdited = true
      for (const value of [`${title} edited`, title]) {
        await page.getByRole("button", { name: "Edit title", exact: true }).filter({ visible: true }).click()
        const editor = page.getByRole("textbox", { name: "Title", exact: true })
        await editor.fill(value)
        await write(page, api, "PATCH", 204, () => editor.press("Enter"))
        await expect(page.getByRole("heading", { name: `#${number} ${value}`, exact: true }).filter({ visible: true })).toBeVisible({ timeout: GITHUB_TIMEOUT_MS })
      }
      titleEdited = false
    })

    await liveStep("Add and remove an existing label", async step => {
      const labels = JSON.parse(await gh("api", `repos/${LIVE_REPO}/labels?per_page=100`)) as { name: string }[]
      step.skip(!labels.length, "This repository has no existing labels. The live test never creates labels.")
      const current = JSON.parse(await gh("api", `repos/${LIVE_REPO}/issues/${number}/labels?per_page=100`)) as { name: string }[]
      const label = labels.find(label => !current.some(applied => applied.name === label.name))
      step.skip(!label, "Every listed label is already applied. Existing label assignments stay unchanged.")
      await page.getByRole("button", { name: "Change labels", exact: true }).filter({ visible: true }).click()
      const search = page.getByRole("combobox", { name: "Search labels", exact: true })
      await search.fill(label!.name)
      const option = page.getByRole("option", { name: label!.name, exact: true })
      await expect(option).toHaveAttribute("aria-selected", "false")
      addedLabel = label!.name
      await write(page, `${api}/labels`, "POST", 204, () => option.click())
      await expect(option).toHaveAttribute("aria-selected", "true")
      await write(page, `${api}/labels`, "POST", 204, () => option.click())
      await expect(option).toHaveAttribute("aria-selected", "false")
      addedLabel = null
      await search.press("Escape")
    })

    const section = (label: string) => page.getByRole("navigation", { name: "Pull request sections" }).filter({ visible: true }).getByRole("button", { name: label, exact: true })
    await liveStep("Read the per-run status check", async () => {
      await section("Checks").click()
      await expect(page.getByText(STATUS_CONTEXT, { exact: true }).filter({ visible: true })).toBeVisible({ timeout: GITHUB_TIMEOUT_MS })
    })

    const file = (pattern: RegExp) => page.getByRole("button", { name: pattern }).filter({ visible: true })
    const diff = await liveStep("Read changed files and stage an inline comment", async () => {
      await section("Files").click()
      await expect(file(/^src\/main\.rs modified/)).toBeVisible({ timeout: GITHUB_TIMEOUT_MS })
      await expect(file(/^src\/farewell\.rs added/)).toBeVisible()
      await expect(file(/^NOTES\.txt → docs-notes\.txt renamed/)).toBeVisible()
      await expect(file(/^logo\.bin added/)).toBeVisible()
      await liveStep("Mark and unmark a viewed file", async () => {
        const checkbox = page.getByRole("checkbox", { name: `Viewed ${MAIN}`, exact: true }).filter({ visible: true })
        await expect(checkbox).not.toBeChecked()
        viewed = true
        await write(page, `${api}/viewed`, "PUT", 204, () => checkbox.check())
        await expect(checkbox).toBeChecked()
        await write(page, `${api}/viewed`, "PUT", 204, () => checkbox.uncheck())
        await expect(checkbox).not.toBeChecked()
        viewed = false
      })
      await file(/^src\/main\.rs modified/).click()
      const diff = page.getByRole("region", { name: `Diff for ${MAIN}`, exact: true }).filter({ visible: true })
      await expect(diff).toBeVisible({ timeout: GITHUB_TIMEOUT_MS })
      await diff.getByRole("button", { name: "Comment on line 5 (new side)", exact: true }).click()
      const draft = diff.locator('[data-line-widget="draft-editor"][data-side="new"][data-line="5"]')
      await draft.getByLabel("Comment", { exact: true }).fill(LINE_COMMENT)
      await draft.getByRole("button", { name: "Add draft comment", exact: true }).click()
      await expect(diff.locator("[data-draft-id]")).toContainText(LINE_COMMENT)
      return diff
    })

    await section("Conversation").click()
    const comment = page.getByLabel("Conversation comment", { exact: true }).filter({ visible: true })
    await liveStep("Find issue 1 with reference autocomplete", async () => {
      await comment.fill("#1")
      const suggestion = page.getByRole("listbox", { name: "Markdown suggestions", exact: true }).getByRole("option", { name: /^#1 / })
      await expect(suggestion).toBeVisible({ timeout: GITHUB_TIMEOUT_MS })
      await suggestion.click()
      await expect(comment).toHaveValue("#1 ")
      await comment.fill("")
    })
    await liveStep("Post, edit and delete an owned comment", async () => {
      commentPosted = true
      await comment.fill(commentText)
      const posted = await write(page, `${api}/comments`, "POST", 201, () => page.getByRole("button", { name: "Post comment", exact: true }).filter({ visible: true }).click())
      const { id } = await posted.json() as { id: string }
      const article = (body: string) => page.locator("article").filter({ has: page.getByText(body, { exact: true }) }).filter({ visible: true })
      await article(commentText).getByRole("button", { name: "Edit comment", exact: true }).click({ timeout: GITHUB_TIMEOUT_MS })
      await page.getByRole("textbox", { name: "Edit comment", exact: true }).fill(editedComment)
      await write(page, `${api}/comments/${encodeURIComponent(id)}`, "PATCH", 200, () => page.getByRole("textbox", { name: "Edit comment", exact: true }).press("Control+Enter"))
      await expect(article(editedComment)).toBeVisible({ timeout: GITHUB_TIMEOUT_MS })
      await article(editedComment).getByRole("button", { name: "Delete", exact: true }).click()
      await write(page, `${api}/comments/${encodeURIComponent(id)}`, "DELETE", 204, () => article(editedComment).getByRole("button", { name: "Confirm delete?", exact: true }).click())
      await expect(article(editedComment)).toHaveCount(0)
      commentPosted = false
    })
    await liveStep("An author can submit only a comment review", async () => {
      const verdict = page.getByLabel("Verdict", { exact: true }).filter({ visible: true })
      await expect(verdict.locator("option")).toHaveText(["Comment"])
      await verdict.selectOption("comment")
      await page.getByLabel("Review summary", { exact: true }).filter({ visible: true }).fill(REVIEW)
      await write(page, `${api}/reviews`, "POST", 201, () => page.getByRole("button", { name: "Submit review", exact: true }).filter({ visible: true }).click())
    })

    await liveStep("Reply, resolve and unresolve the review thread", async () => {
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
    })

    const button = (label: string) => page.getByRole("button", { name: label, exact: true }).filter({ visible: true })
    await liveStep("Convert the run PR to draft and back", async () => {
      await section("Conversation").click()
      await write(page, `${api}/state`, "PUT", 204, () => button("Convert to draft").click())
      await expect(button("Ready for review")).toBeVisible({ timeout: GITHUB_TIMEOUT_MS })
      await write(page, `${api}/state`, "PUT", 204, () => button("Ready for review").click())
      await expect(button("Convert to draft")).toBeVisible({ timeout: GITHUB_TIMEOUT_MS })
    })
    await liveStep("Update the isolated head only when it is behind", async step => {
      const compare = `repos/${LIVE_REPO}/compare/${base}...${head}`
      const behind = Number(await gh("api", compare, "--jq", ".behind_by"))
      expect(Number.isSafeInteger(behind) && behind >= 0).toBe(true)
      step.skip(behind === 0, "The run branch is not behind its base. No branch update is needed.")
      const updated = await write(page, `${api}/update-branch`, "POST", 204, () => button("Update branch").click({ timeout: GITHUB_TIMEOUT_MS }))
      expect(updated.request().postDataJSON().method).toBe("merge")
      await expect.poll(async () => Number(await gh("api", compare, "--jq", ".behind_by")), { timeout: GITHUB_TIMEOUT_MS }).toBe(0)
    })

    await liveStep("Find issue 1 and attach it to chat", async () => {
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
    })

    await liveStep("Find and open the run PR in Pull requests", async () => {
      await page.getByRole("button", { name: "Search everything", exact: true }).filter({ visible: true }).click()
      const palette = page.getByRole("dialog", { name: "Go to anything", exact: true })
      await palette.getByRole("combobox").fill(">Pull requests")
      await palette.getByRole("option", { name: "Pull requests", exact: true }).click()
      const search = page.getByRole("region", { name: "Pull requests", exact: true }).filter({ visible: true })
      await search.getByRole("combobox", { name: "Repository scope", exact: true }).selectOption(JSON.stringify({ host: HOST, repo: LIVE_REPO }))
      const query = search.getByRole("textbox", { name: "Search pull requests", exact: true })
      await query.fill(stamp)
      await query.press("Enter")
      const own = search.getByRole("button", { name: new RegExp(`#${number} ${title}$`) })
      await expect(async () => {
        if (!await own.isVisible()) await search.getByRole("button", { name: "Refresh", exact: true }).click()
        await expect(own).toBeVisible()
      }).toPass({ timeout: GITHUB_TIMEOUT_MS, intervals: [2000, 5000, 10000] })
      await expect(search.locator("[data-close-key]")).toHaveCount(1)
      await own.click()
      await expect(page.getByRole("heading", { name, exact: true }).filter({ visible: true })).toBeVisible({ timeout: GITHUB_TIMEOUT_MS })
    })

    await liveStep("Close and reopen the run PR", async () => {
      await section("Conversation").click()
      await button("Close pull request").click()
      await write(page, `${api}/state`, "PUT", 204, () => button("Confirm close?").click())
      await write(page, `${api}/state`, "PUT", 204, () => button("Reopen pull request").click({ timeout: GITHUB_TIMEOUT_MS }))
      await expect(button("Close pull request")).toBeVisible({ timeout: GITHUB_TIMEOUT_MS })
    })

    await liveStep("Squash merge into the isolated run base and verify it", async () => {
      const refs = JSON.parse(await gh("api", `repos/${LIVE_REPO}/pulls/${number}`, "--jq", "{base: .base.ref, head: .head.ref}"))
      expect(refs).toEqual({ base, head })
      await page.getByLabel("Merge method", { exact: true }).filter({ visible: true }).selectOption("squash", { timeout: GITHUB_TIMEOUT_MS })
      await button("Merge options").click()
      await page.getByRole("menuitem", { name: "Merge now", exact: true }).click()
      const confirmation = page.getByRole("alertdialog", { name: "Merge pull request?", exact: true })
      await confirmation.getByRole("button", { name: "Merge", exact: true }).click()
      const merged = await write(page, `${api}/merge`, "POST", 204, () => confirmation.getByRole("button", { name: "Confirm merge?", exact: true }).click())
      expect(merged.request().postDataJSON().method).toBe("squash")
      expect(JSON.parse(await gh("api", `repos/${LIVE_REPO}/pulls/${number}`, "--jq", "{merged: .merged}"))).toEqual({ merged: true })
    })
  } finally {
    expect.soft(errors).toEqual([])
  }
})
