import { test, expect as baseExpect, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { randomUUID } from "node:crypto"
import { readFileSync } from "node:fs"
import { readFile, writeFile } from "node:fs/promises"
import { request as httpsRequest } from "node:https"
import { join } from "node:path"
import { promisify } from "node:util"
import { hideSidebarSheet, openSettings } from "./settings"

/** The Gitea or Forgejo server the live run writes to, `name[:port]`. Unset, the spec skips. */
const HOST = process.env.CAUDRA_E2E_FORGE_LIVE_HOST
const TOKEN = process.env.CAUDRA_E2E_FORGE_LIVE_TOKEN
const KIND = process.env.CAUDRA_E2E_FORGE_LIVE_KIND ?? "forgejo"
const REVIEWER = process.env.CAUDRA_E2E_FORGE_LIVE_REVIEWER
const CA_FILE = process.env.CAUDRA_INTEGRATIONS_CA_FILE
const CA = CA_FILE ? readFileSync(CA_FILE) : undefined
const SERVICES: Record<string, string> = { gitea: "Gitea", forgejo: "Forgejo" }
const BASE = "main"
const HEAD = "feature"
const FILE = "greeting.txt"
const LINES = "Hello\nfrom\nthe\nlive\nrun\n"
const LABEL = "live-check"
const LABEL_COLOR = "#00aabb"
const COMMENT = "Live run conversation comment."
const LINE_COMMENT = "These lines read well together."
const REPLY = "Agreed, they stay."
const REVIEW = "Live run review."
const ISSUE_TITLE = "Show the greeting on screen"
const ISSUE_TEXT = "The greeting as it looks:"
const ATTACHMENT_ALT = "The greeting on screen"
const ATTACHMENT_NAME = "greeting.png"
const PNG = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==", "base64")
const LIVE_TIMEOUT_MS = 480_000
const SERVICE_TIMEOUT_MS = 60_000
const PROCESS_TIMEOUT_MS = 60_000
const STEP_TIMEOUT_MS = 120_000
const CLEANUP_TIMEOUT_MS = 120_000
const TOKEN_REFUSED = "Could not enter the access token"
const BRANCH_DELETED = "Branch deleted"
/** Thread replies arrived in Gitea 1.27 and Forgejo 18. */
const REPLY_SINCE: Record<string, [number, number]> = { gitea: [1, 27], forgejo: [18, 0] }
const expect = baseExpect.configure({ timeout: SERVICE_TIMEOUT_MS })
const cleanups = new Map<string, () => Promise<string[]>>()
const tracing = new Set<string>()
const exec = promisify(execFile)

type Runtime = { binary: string; env: Record<string, string>; project: string }
type Answer = { status: number; text: string }
type Body = { type: string; data: Buffer }

test.skip(!HOST || !TOKEN, "Set CAUDRA_E2E_FORGE_LIVE_HOST and CAUDRA_E2E_FORGE_LIVE_TOKEN to run the live Gitea or Forgejo test")
test.use({ trace: "off", video: "off", actionTimeout: SERVICE_TIMEOUT_MS, navigationTimeout: SERVICE_TIMEOUT_MS })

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
  expect.soft(failures, "The run repository is deleted").toEqual([])
})

/** One call to the server's API with the run's token, trusting only `CA_FILE` when it is set. */
function call(method: string, path: string, body?: Body): Promise<Answer> {
  return new Promise((resolve, reject) => {
    const headers = { authorization: `token ${TOKEN}`, accept: "application/json", ...(body ? { "content-type": body.type, "content-length": body.data.length } : {}) }
    const request = httpsRequest(`https://${HOST}/api/v1/${path}`, { method, ca: CA, headers, timeout: SERVICE_TIMEOUT_MS }, response => {
      const chunks: Buffer[] = []
      response.on("data", chunk => chunks.push(chunk))
      response.on("end", () => resolve({ status: response.statusCode ?? 0, text: Buffer.concat(chunks).toString("utf8") }))
      response.on("error", reject)
    })
    request.on("timeout", () => request.destroy(new Error(`${method} ${path} timed out`)))
    request.on("error", reject)
    request.end(body?.data)
  })
}

async function api<T>(method: string, path: string, json?: unknown): Promise<T> {
  const answer = await call(method, path, json === undefined ? undefined : { type: "application/json", data: Buffer.from(JSON.stringify(json)) })
  if (answer.status < 200 || answer.status >= 300) throw new Error(`${method} ${path} answered ${answer.status}: ${answer.text.slice(0, 200)}`)
  return (answer.text ? JSON.parse(answer.text) : null) as T
}

async function upload(path: string, name: string, type: string, bytes: Buffer) {
  const boundary = `caudra-${randomUUID()}`
  const data = Buffer.concat([
    Buffer.from(`--${boundary}\r\nContent-Disposition: form-data; name="attachment"; filename="${name}"\r\nContent-Type: ${type}\r\n\r\n`),
    bytes,
    Buffer.from(`\r\n--${boundary}--\r\n`),
  ])
  const answer = await call("POST", path, { type: `multipart/form-data; boundary=${boundary}`, data })
  if (answer.status !== 201) throw new Error(`POST ${path} answered ${answer.status}: ${answer.text.slice(0, 200)}`)
  return JSON.parse(answer.text) as { browser_download_url: string }
}

/** Git reaches the server with the token in a header from the environment, never in a URL or argument. */
function gitEnv(login: string): NodeJS.ProcessEnv {
  return {
    ...process.env,
    GIT_TERMINAL_PROMPT: "0",
    GIT_CONFIG_COUNT: "2",
    GIT_CONFIG_KEY_0: "credential.helper",
    GIT_CONFIG_VALUE_0: "",
    GIT_CONFIG_KEY_1: `http.https://${HOST}/.extraHeader`,
    GIT_CONFIG_VALUE_1: `Authorization: Basic ${Buffer.from(`${login}:${TOKEN}`).toString("base64")}`,
    ...(CA_FILE ? { GIT_SSL_CAINFO: CA_FILE } : {}),
    GIT_AUTHOR_NAME: "Caudra live run",
    GIT_AUTHOR_EMAIL: "live@example.invalid",
    GIT_COMMITTER_NAME: "Caudra live run",
    GIT_COMMITTER_EMAIL: "live@example.invalid",
  }
}

async function checkout(runtime: Runtime, login: string, repo: string) {
  const root = join(runtime.project, repo)
  const env = gitEnv(login)
  const git = (cwd: string, ...args: string[]) => exec("git", args, { cwd, env, timeout: PROCESS_TIMEOUT_MS, killSignal: "SIGKILL" })
  await git(runtime.project, "clone", "-q", `https://${HOST}/${login}/${repo}.git`, root)
  await git(root, "config", "commit.gpgsign", "false")
  await git(root, "switch", "-q", "-c", HEAD)
  await writeFile(join(root, FILE), LINES)
  await git(root, "add", FILE)
  await git(root, "commit", "-q", "-m", "Add a greeting")
  await git(root, "push", "-q", "-u", "origin", HEAD)
  return root
}

/** The repository's issue, with an uploaded image in its body. */
async function seedIssue(full: string, login: string) {
  const issue = await api<{ number: number }>("POST", `repos/${full}/issues`, { title: ISSUE_TITLE, body: ISSUE_TEXT, assignees: [login] })
  const asset = await upload(`repos/${full}/issues/${issue.number}/assets`, ATTACHMENT_NAME, "image/png", PNG)
  await api("PATCH", `repos/${full}/issues/${issue.number}`, { body: `${ISSUE_TEXT}\n\n![${ATTACHMENT_ALT}](${asset.browser_download_url})` })
  return issue.number
}

function repliesSupported(version: string) {
  const [major = 0, minor = 0] = version.split(/[.+-]/).map(Number)
  const [sinceMajor, sinceMinor] = REPLY_SINCE[KIND]!
  return major > sinceMajor || (major === sinceMajor && minor >= sinceMinor)
}

async function signIn(page: Page, runtime: Runtime, cwd: string) {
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
    }, { timeout: SERVICE_TIMEOUT_MS }),
    action(),
  ])
  expect(result.status(), `${method} ${new URL(result.url()).pathname}`).toBe(status)
  return result
}

async function connect(page: Page) {
  await openSettings(page)
  await page.getByTestId("open-integrations").click()
  const settings = page.getByRole("dialog", { name: "Integrations", exact: true })
  const service = settings.locator("section").filter({ has: page.getByRole("heading", { name: SERVICES[KIND], exact: true }) })
  await service.getByLabel("Host", { exact: true }).fill(HOST!)
  try {
    await service.locator('input[type="password"]').fill(TOKEN!)
  } catch {
    throw new Error(TOKEN_REFUSED)
  }
  await write(page, "/api/integrations/connections", "POST", 201, () => service.getByRole("button", { name: "Connect", exact: true }).click())
  await expect(service.getByRole("listitem").filter({ hasText: HOST! })).toBeVisible()
  await settings.getByRole("button", { name: "Close", exact: true }).click()
  await hideSidebarSheet(page)
}

async function pickLine(page: Page, diff: Locator, line: number, key: "Enter" | "Shift+Enter") {
  await diff.getByRole("button", { name: `Comment on line ${line} (new side)`, exact: true }).focus()
  await page.keyboard.press(key)
}

test("creates, reviews, merges and cleans up its own pull request on a live Gitea or Forgejo server", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "One live run per invocation")
  test.skip(!SERVICES[KIND], "CAUDRA_E2E_FORGE_LIVE_KIND is gitea or forgejo")
  test.setTimeout(LIVE_TIMEOUT_MS)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8")) as Runtime
  const { login } = await api<{ login: string }>("GET", "user")
  const { version } = await api<{ version: string }>("GET", "version")
  const repo = `caudra-live-${new Date().toISOString().replace(/\D/g, "").slice(0, 14)}-${randomUUID().slice(0, 8)}`
  const full = `${login}/${repo}`
  const title = `Live run ${repo}`
  const ranges = KIND === "forgejo"
  const errors: string[] = []
  let created = false
  cleanups.set(info.testId, async () => {
    if (!created) return []
    const answer = await call("DELETE", `repos/${full}`)
    return [204, 404].includes(answer.status) ? [] : [`DELETE repos/${full} answered ${answer.status}`]
  })

  const { root, issue } = await test.step("Create the run repository, branch, label and issue", async () => {
    created = true
    await api("POST", "user/repos", { name: repo, private: true, auto_init: true, default_branch: BASE })
    const root = await checkout(runtime, login, repo)
    await api("POST", `repos/${full}/labels`, { name: LABEL, color: LABEL_COLOR })
    if (REVIEWER) await api("PUT", `repos/${full}/collaborators/${REVIEWER}`, { permission: "read" })
    return { root, issue: await seedIssue(full, login) }
  }, { timeout: STEP_TIMEOUT_MS })
  page.on("pageerror", error => errors.push(error.message))

  try {
    const session = await test.step("Sign in and connect before recording the trace", async () => {
      const session = await signIn(page, runtime, root)
      await connect(page)
      await page.reload()
      await expect(page.locator('input[type="password"]')).toHaveCount(0)
      await page.context().tracing.start({ screenshots: true, snapshots: true, sources: false })
      tracing.add(info.testId)
      return session
    })

    const { api: route, number } = await test.step("Create the pull request from the Changes panel", async () => {
      await page.goto(`${session}?panel=changes`)
      await page.getByRole("button", { name: "Create pull request", exact: true }).filter({ visible: true }).click()
      const form = page.getByRole("dialog", { name: "Create pull request", exact: true })
      await form.getByLabel("Base branch", { exact: true }).fill(BASE)
      await form.getByLabel("Title", { exact: true }).fill(title)
      const answer = await write(page, "/api/integrations/change-requests", "POST", 201, () => form.getByRole("button", { name: "Create pull request", exact: true }).click())
      const { number } = await answer.json() as { number: number }
      await expect(page.getByRole("heading", { name: `#${number} ${title}`, exact: true }).filter({ visible: true })).toBeVisible()
      return { api: `/api/integrations/change-requests/${number}`, number }
    })
    const section = (name: string) => page.getByRole("navigation", { name: "Pull request sections", exact: true }).filter({ visible: true }).getByRole("button", { name, exact: true })
    const button = (name: string) => page.getByRole("button", { name, exact: true }).filter({ visible: true })

    await test.step("Comment and react", async () => {
      await section("Conversation").click()
      await page.getByLabel("Conversation comment", { exact: true }).filter({ visible: true }).fill(COMMENT)
      await write(page, `${route}/comments`, "POST", 201, () => button("Post comment").click())
      await expect(page.locator("article").filter({ hasText: COMMENT }).filter({ visible: true })).toBeVisible()
      await button("Add a reaction").first().click()
      await write(page, `${route}/reactions`, "PUT", 204, () => page.getByRole("button", { name: "Thumbs up", exact: true }).click())
      await expect(button("Thumbs up, 1").first()).toHaveAttribute("aria-pressed", "true")
      const reactions = await api<{ content: string; user: { login: string } }[]>("GET", `repos/${full}/issues/${number}/reactions`)
      expect(reactions.map(reaction => [reaction.content, reaction.user.login])).toEqual([["+1", login]])
    })

    await test.step("Add the run label", async () => {
      await button("Change labels").click()
      await page.getByRole("combobox", { name: "Search labels", exact: true }).fill(LABEL)
      const option = page.getByRole("option", { name: LABEL, exact: true })
      await write(page, `${route}/labels`, "POST", 204, () => option.click())
      await expect(option).toHaveAttribute("aria-selected", "true")
      await page.getByRole("combobox", { name: "Search labels", exact: true }).press("Escape")
      const labels = await api<{ name: string }[]>("GET", `repos/${full}/issues/${number}/labels`)
      expect(labels.map(label => label.name)).toEqual([LABEL])
    })

    await test.step("Request the reviewer", async step => {
      step.skip(!REVIEWER, "Set CAUDRA_E2E_FORGE_LIVE_REVIEWER to a second user's login to request a review")
      await button("Change reviewers").click()
      await page.getByRole("combobox", { name: "Search people with access", exact: true }).fill(REVIEWER!)
      await write(page, `${route}/reviewers`, "POST", 204, () => page.getByRole("option", { name: new RegExp(`^${REVIEWER}`) }).click())
      await page.getByRole("combobox", { name: "Search people with access", exact: true }).press("Escape")
      const pull = await api<{ requested_reviewers: { login: string }[] | null }>("GET", `repos/${full}/pulls/${number}`)
      expect(pull.requested_reviewers?.map(user => user.login)).toEqual([REVIEWER])
    })

    const file = page.getByRole("button", { name: new RegExp(`^${FILE.replace(".", "\\.")} added`) }).filter({ visible: true })
    const diff = page.getByRole("region", { name: `Diff for ${FILE}`, exact: true }).filter({ visible: true })
    const anchor = ranges ? `${FILE}:2-3 (new side)` : `${FILE}:3 (new side)`
    await test.step("Draft a line comment and mark the file viewed", async () => {
      await section("Files").click()
      await file.click()
      await expect(diff).toContainText("live")
      if (ranges) await pickLine(page, diff, 2, "Enter")
      await pickLine(page, diff, 3, ranges ? "Shift+Enter" : "Enter")
      const draft = diff.locator('[data-line-widget="draft-editor"][data-side="new"][data-line="3"]')
      await expect(draft).toContainText(anchor)
      await draft.getByLabel("Comment", { exact: true }).fill(LINE_COMMENT)
      await draft.getByRole("button", { name: "Add draft comment", exact: true }).click()
      await expect(diff.locator("[data-draft-id]")).toContainText(LINE_COMMENT)
      const viewed = page.getByRole("checkbox", { name: `Viewed ${FILE}`, exact: true }).filter({ visible: true })
      await write(page, `${route}/viewed`, "PUT", 204, () => viewed.check())
      await expect(viewed).toBeChecked()
    })

    await test.step("Submit the review with its line comment", async () => {
      await section("Conversation").click()
      const verdict = page.getByLabel("Verdict", { exact: true }).filter({ visible: true })
      await expect(verdict.locator("option")).toHaveText(["Comment"])
      await page.getByLabel("Review summary", { exact: true }).filter({ visible: true }).fill(REVIEW)
      await write(page, `${route}/reviews`, "POST", 201, () => button("Submit review").click())
      const reviews = await api<{ id: number; body: string }[]>("GET", `repos/${full}/pulls/${number}/reviews`)
      const review = reviews.find(review => review.body === REVIEW)
      expect(review, "The review reached the server").toBeTruthy()
      const comments = await api<{ path: string; body: string }[]>("GET", `repos/${full}/pulls/${number}/reviews/${review!.id}/comments`)
      expect(comments.map(comment => [comment.path, comment.body])).toEqual([[FILE, LINE_COMMENT]])
    })

    await test.step(repliesSupported(version) ? "Reply to the review thread" : "The review thread offers no reply", async () => {
      await section("Files").click()
      await file.click()
      const thread = diff.locator("details[data-thread-id]").filter({ hasText: LINE_COMMENT })
      await expect(thread).toBeVisible()
      await expect(thread.locator("summary")).toContainText(anchor)
      const reply = thread.getByLabel("Reply to thread", { exact: true })
      if (!repliesSupported(version)) {
        await expect(reply).toHaveCount(0)
        await expect(thread.getByRole("button", { name: "Reply", exact: true })).toHaveCount(0)
        return
      }
      await reply.fill(REPLY)
      await write(page, /\/threads\/[^/]+\/replies$/, "POST", 201, () => thread.getByRole("button", { name: "Reply", exact: true }).click())
      await expect(thread).toContainText(REPLY)
    })

    await test.step("Merge the pull request", async () => {
      await section("Conversation").click()
      await page.getByLabel("Merge method", { exact: true }).filter({ visible: true }).selectOption("merge")
      await button("Merge options").click()
      await page.getByRole("menuitem", { name: "Merge now", exact: true }).click()
      const confirmation = page.getByRole("alertdialog", { name: "Merge pull request?", exact: true })
      await confirmation.getByRole("button", { name: "Merge", exact: true }).click()
      const merged = await write(page, `${route}/merge`, "POST", 204, () => confirmation.getByRole("button", { name: "Confirm merge?", exact: true }).click())
      expect(merged.request().postDataJSON().method).toBe("merge")
      expect((await api<{ merged: boolean }>("GET", `repos/${full}/pulls/${number}`)).merged).toBe(true)
    })

    await test.step("Delete the merged branch", async () => {
      await button("Branch actions").click()
      await page.getByRole("menuitem", { name: `Delete branch ${HEAD}`, exact: true }).click()
      await write(page, `${route}/branch`, "DELETE", 204, () => page.getByRole("menuitem", { name: "Confirm delete?", exact: true }).click())
      await expect(page.getByText(BRANCH_DELETED, { exact: true })).toBeVisible()
      expect((await call("GET", `repos/${full}/branches/${HEAD}`)).status).toBe(404)
    })

    await test.step("Find the issue and show its attachment through the server", async () => {
      await page.getByRole("button", { name: "Search everything", exact: true }).filter({ visible: true }).click()
      const palette = page.getByRole("dialog", { name: "Go to anything", exact: true })
      await palette.getByRole("combobox").fill(">Find an issue")
      await palette.getByRole("option", { name: "Find an issue", exact: true }).click()
      const issues = page.getByRole("dialog", { name: "Find an issue", exact: true })
      const connection = issues.getByRole("combobox", { name: "Connection", exact: true })
      const value = await connection.locator("option").filter({ hasText: HOST! }).getAttribute("value")
      expect(value).not.toBeNull()
      await connection.selectOption(value!)
      const heading = `${full}#${issue}: ${ISSUE_TITLE}`
      await issues.getByRole("option", { name: new RegExp(`^${heading.replace(/[.#]/g, "\\$&")}`) }).click()
      await expect(issues.getByRole("heading", { name: heading, exact: true })).toBeVisible()
      await issues.getByText(ISSUE_TEXT, { exact: true }).scrollIntoViewIfNeeded()
      const image = issues.getByRole("img", { name: ATTACHMENT_ALT, exact: true })
      await expect(image).toHaveAttribute("src", /^\/remote-media\//)
      await expect.poll(() => image.evaluate(image => (image as HTMLImageElement).naturalWidth)).toBeGreaterThan(0)
      await page.keyboard.press("Escape")
    })
  } finally {
    expect.soft(errors).toEqual([])
  }
})
