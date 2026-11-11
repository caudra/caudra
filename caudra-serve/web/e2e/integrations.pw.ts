import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"
import { hideSidebarSheet, openSettings } from "./settings"

const exec = promisify(execFile)
const TITLE = "Move the greeting into its own module"
const MAIN = "src/main.rs"
const GREETING = "src/greeting.rs"
const BODY = "no behaviour change"
const THREAD = "Should this greet the user by name rather than the world?"
const REPLY = "The next change will add the user name."
const COMMENT = "The module extraction looks good."
const REVIEW = "Approved after reviewing the diff and checks."
const TOKEN = "fixture-token"
const API = "/api/integrations/change-requests/7"
const ISSUE_TITLE = "ACME-1: Reconnect drops the session"
const ISSUE_CODE = "session 4711: resume refused: token expired"
const GITHUB_ISSUE = "octo/hello#3: Greeting is not localized"
const ISSUE_SITE = "acme.atlassian.net"
const LINE_COMMENT = "Keep the greeting callable from this entry point."
const CREATE_TITLE = "Add a farewell"
const CREATE_BODY = "Say goodbye when the program finishes.\n"

test.skip(!!process.env.CAUDRA_E2E_GITHUB_LIVE_REPO, "The server answers from GitHub, not from fixtures, while CAUDRA_E2E_GITHUB_LIVE_REPO is set")

async function fixture(name: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, name)
  const env = { ...runtime.env, GIT_AUTHOR_NAME: "Ada Lovelace", GIT_AUTHOR_EMAIL: "ada@example.invalid", GIT_COMMITTER_NAME: "Ada Lovelace", GIT_COMMITTER_EMAIL: "ada@example.invalid" }
  const git = async (...args: string[]) => (await exec("git", args, { cwd: root, env })).stdout.trim()
  await mkdir(join(root, "src"), { recursive: true })
  await git("init", "-q", "-b", "feature")
  await git("config", "commit.gpgsign", "false")
  await git("remote", "add", "origin", "https://github.com/octo/hello.git")
  await writeFile(join(root, MAIN), 'fn main() {\n    println!("Hello, world!");\n}\n')
  await git("add", MAIN)
  await git("commit", "-q", "-m", "Add greeting")
  return { runtime, root, git }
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

async function write(page: Page, path: string, method: string, status: number, action: () => Promise<unknown>) {
  const [result] = await Promise.all([
    page.waitForResponse(response => new URL(response.url()).pathname === path && response.request().method() === method),
    action(),
  ])
  expect(result.status(), `${method} ${path}`).toBe(status)
  await expect(page.getByRole("alert").filter({ visible: true })).toHaveCount(0)
  return result.request().postDataJSON()
}

test("connects an integration, reviews a pull request, replies, resolves and merges", async ({ page }, info) => {
  test.setTimeout(120_000)
  const { runtime, root } = await fixture(`integrations-${info.project.name}`)
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  try {
    const session = await signIn(page, runtime, root)
    await openSettings(page)
    await page.getByTestId("open-integrations").click()
    const settings = page.getByRole("dialog", { name: "Integrations", exact: true })
    await expect(settings).toBeVisible()
    const service = settings.locator("section").filter({ has: page.getByRole("heading", { name: "GitHub", exact: true }) })
    await service.getByRole("radio", { name: "Token", exact: true }).check()
    await service.locator('input[type="password"]').fill(TOKEN)
    await write(page, "/api/integrations/connections", "POST", 201, () => service.getByRole("button", { name: "Connect", exact: true }).click())
    await expect(service.getByText("ada", { exact: true })).toBeVisible()
    await expect(service.getByText("connected", { exact: true })).toBeVisible()
    await settings.getByRole("button", { name: "Close", exact: true }).click()
    await hideSidebarSheet(page)

    await page.goto(`${session}?panel=changes`)
    const chip = page.getByRole("button", { name: new RegExp(`^#7 ${TITLE}`) }).filter({ visible: true })
    await expect(chip).toBeVisible()
    await chip.click()
    await expect(page.getByRole("tab", { name: `#7 ${TITLE}`, exact: true }).filter({ visible: true })).toHaveAttribute("aria-selected", "true")
    await expect(page.getByRole("heading", { name: `#7 ${TITLE}`, exact: true }).filter({ visible: true })).toBeVisible()
    await expect(page.getByText(BODY, { exact: true }).filter({ visible: true })).toBeVisible()

    const section = (name: string) => page.getByRole("navigation", { name: "Pull request sections" }).filter({ visible: true }).getByRole("button", { name, exact: true })
    await section("Checks").click()
    await expect(page.getByRole("link", { name: "build", exact: true }).filter({ visible: true })).toBeVisible()
    await expect(page.getByRole("link", { name: "test", exact: true }).filter({ visible: true })).toBeVisible()

    await section("Files").click()
    const main = page.getByRole("button", { name: /^src\/main\.rs modified/ }).filter({ visible: true })
    await expect(main).toBeVisible()
    await expect(page.getByRole("button", { name: new RegExp(`^${GREETING.replace(".", "\\.")} added`) }).filter({ visible: true })).toBeVisible()
    await main.click()
    const diff = page.getByRole("region", { name: `Diff for ${MAIN}`, exact: true }).filter({ visible: true })
    await expect(diff).toBeVisible()
    const threadSlot = diff.locator('[data-line-widget="PRRT_kwDOhello0001"][data-side="new"][data-line="4"]')
    const thread = threadSlot.locator('details[data-thread-id="PRRT_kwDOhello0001"]')
    await expect(thread).toContainText(THREAD)
    await expect(threadSlot.locator("xpath=preceding-sibling::*[1]")).toContainText("greeting::hello")
    await expect(thread.locator("summary")).toContainText(`${MAIN}:4 (new side)`)
    await expect(thread.locator("summary")).toContainText("Unresolved")
    await thread.getByLabel("Reply to thread", { exact: true }).fill(REPLY)
    await write(page, `${API}/threads/PRRT_kwDOhello0001/replies`, "POST", 201, () => thread.getByRole("button", { name: "Reply", exact: true }).click())
    await write(page, `${API}/threads/PRRT_kwDOhello0001/resolved`, "PUT", 204, () => thread.getByRole("button", { name: "Resolve thread", exact: true }).click())

    const lineAction = diff.getByRole("button", { name: "Comment on line 4 (new side)", exact: true })
    await lineAction.focus()
    await lineAction.click()
    const draft = diff.locator('[data-line-widget="draft-editor"][data-side="new"][data-line="4"]')
    await draft.getByLabel("Comment", { exact: true }).fill(LINE_COMMENT)
    await draft.getByRole("button", { name: "Add draft comment", exact: true }).click()
    await expect(diff.locator("[data-draft-id]")).toContainText(LINE_COMMENT)

    await section("Conversation").click()
    await page.getByLabel("Conversation comment", { exact: true }).filter({ visible: true }).fill(COMMENT)
    await write(page, `${API}/comments`, "POST", 201, () => page.getByRole("button", { name: "Post comment", exact: true }).filter({ visible: true }).click())
    await page.getByLabel("Verdict", { exact: true }).filter({ visible: true }).selectOption("approve")
    await page.getByLabel("Review summary", { exact: true }).filter({ visible: true }).fill(REVIEW)
    const review = await write(page, `${API}/reviews`, "POST", 201, () => page.getByRole("button", { name: "Submit review", exact: true }).filter({ visible: true }).click())
    expect(review).toEqual({ verdict: "approve", body: REVIEW, comments: [{ path: MAIN, line: 4, start_line: null, side: "new", body: LINE_COMMENT }] })

    await page.getByLabel("Merge method", { exact: true }).filter({ visible: true }).selectOption("squash")
    await page.getByRole("button", { name: "Merge pull request", exact: true }).filter({ visible: true }).click()
    const confirmation = page.getByRole("alertdialog", { name: "Merge pull request?", exact: true })
    await expect(confirmation).toBeVisible()
    const merge = await write(page, `${API}/merge`, "POST", 204, () => confirmation.getByRole("button", { name: "Merge", exact: true }).click())
    expect(merge.method).toBe("squash")
    expect(merge.expected_head_sha).toBe("c0ffee0000000000000000000000000000000007")
    await expect(confirmation).not.toBeVisible()
  } finally {
    expect(errors).toEqual([])
  }
})

test("connects an issue tracker, attaches an issue and switches to repository issues", async ({ page }, info) => {
  test.setTimeout(120_000)
  const { runtime, root } = await fixture(`issues-${info.project.name}`)
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  try {
    const session = await signIn(page, runtime, root)
    await openSettings(page)
    await page.getByTestId("open-integrations").click()
    const settings = page.getByRole("dialog", { name: "Integrations", exact: true })
    const tracker = settings.locator("section").filter({ has: page.getByRole("heading", { name: "Jira", exact: true }) })
    await tracker.getByLabel("Site", { exact: true }).fill(ISSUE_SITE)
    await tracker.locator('input[name="field:email"]').fill("ada@acme.example")
    await tracker.locator('input[type="password"]').fill(TOKEN)
    await write(page, "/api/integrations/connections", "POST", 201, () => tracker.getByRole("button", { name: "Connect", exact: true }).click())
    await expect(tracker.getByText("connected", { exact: true })).toBeVisible()
    const forge = settings.locator("section").filter({ has: page.getByRole("heading", { name: "GitHub", exact: true }) })
    await forge.getByRole("radio", { name: "Token", exact: true }).check()
    await forge.locator('input[type="password"]').fill(TOKEN)
    await write(page, "/api/integrations/connections", "POST", 201, () => forge.getByRole("button", { name: "Connect", exact: true }).click())
    await settings.getByRole("button", { name: "Close", exact: true }).click()
    await hideSidebarSheet(page)

    await page.goto(`${session}?panel=changes`)
    await page.getByRole("button", { name: "Find an issue", exact: true }).filter({ visible: true }).click()
    const picker = page.getByRole("dialog", { name: "Find an issue", exact: true })
    const connection = picker.getByLabel("Connection", { exact: true })
    const siteOption = await connection.locator("option").filter({ hasText: ISSUE_SITE }).getAttribute("value")
    await connection.selectOption(siteOption!)
    await picker.getByRole("option", { name: new RegExp(`^${ISSUE_TITLE}`) }).click()
    await expect(picker.getByRole("heading", { name: ISSUE_TITLE, exact: true })).toBeVisible()
    await expect(picker.locator("pre")).toContainText(ISSUE_CODE)
    await picker.getByRole("button", { name: "Add to chat", exact: true }).click()
    await expect(picker).not.toBeVisible()
    await page.getByRole("button", { name: "Open chat", exact: true }).click()
    await expect(page.getByTestId("attachment-chip").filter({ visible: true })).toContainText("ACME-1")

    await page.getByRole("button", { name: "Search everything", exact: true }).filter({ visible: true }).click()
    const palette = page.getByRole("dialog", { name: "Go to anything", exact: true })
    await palette.getByRole("combobox").fill(">Find an issue")
    await palette.getByRole("option", { name: "Find an issue", exact: true }).click()
    await expect(connection).toHaveValue(siteOption!)
    const forgeOption = await connection.locator("option").filter({ hasText: "github.com" }).getAttribute("value")
    await connection.selectOption(forgeOption!)
    await picker.getByRole("option", { name: new RegExp(`^${GITHUB_ISSUE}`) }).click()
    await expect(picker.getByRole("heading", { name: GITHUB_ISSUE, exact: true })).toBeVisible()
    await page.keyboard.press("Escape")
    await expect(picker).not.toBeVisible()
  } finally {
    expect(errors).toEqual([])
  }
})

test("creates a pull request from a published branch with commit prefills", async ({ page }, info) => {
  test.setTimeout(120_000)
  const { runtime, root, git } = await fixture(`create-request-${info.project.name}`)
  await git("branch", "main")
  await git("switch", "-c", "feature2")
  await writeFile(join(root, "src/farewell.rs"), 'pub fn farewell() -> &\'static str { "Goodbye" }\n')
  await git("add", "src/farewell.rs")
  await git("commit", "-q", "-m", CREATE_TITLE, "-m", CREATE_BODY)
  await git("config", "branch.feature2.remote", "origin")
  await git("config", "branch.feature2.merge", "refs/heads/feature2")
  await git("update-ref", "refs/remotes/origin/feature2", "HEAD")
  const errors: string[] = []
  const pushes: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  page.on("request", request => { if (new URL(request.url()).pathname.endsWith("/git/push")) pushes.push(request.url()) })
  try {
    const session = await signIn(page, runtime, root)
    await openSettings(page)
    await page.getByTestId("open-integrations").click()
    const settings = page.getByRole("dialog", { name: "Integrations", exact: true })
    const service = settings.locator("section").filter({ has: page.getByRole("heading", { name: "GitHub", exact: true }) })
    await service.getByRole("radio", { name: "Token", exact: true }).check()
    await service.locator('input[type="password"]').fill(TOKEN)
    await write(page, "/api/integrations/connections", "POST", 201, () => service.getByRole("button", { name: "Connect", exact: true }).click())
    await settings.getByRole("button", { name: "Close", exact: true }).click()
    await hideSidebarSheet(page)
    await page.goto(`${session}?panel=changes`)
    await page.getByRole("button", { name: "Create pull request", exact: true }).filter({ visible: true }).click()
    const dialog = page.getByRole("dialog", { name: "Create pull request", exact: true })
    await expect(dialog.getByRole("textbox", { name: "Base branch", exact: true })).toHaveValue("main")
    await expect(dialog.getByRole("textbox", { name: "Title", exact: true })).toHaveValue(CREATE_TITLE)
    await expect(dialog.getByRole("textbox", { name: "Description", exact: true })).toHaveValue(CREATE_BODY)
    const request = await write(page, "/api/integrations/change-requests", "POST", 201, () => dialog.getByRole("button", { name: "Create pull request", exact: true }).click())
    expect(request).toEqual({ head: "feature2", base: "main", title: CREATE_TITLE, body: CREATE_BODY, draft: false })
    await expect(dialog).not.toBeVisible()
    await expect(page.getByRole("tab", { name: /^#8(?:\s|$)/ }).filter({ visible: true })).toHaveAttribute("aria-selected", "true")
    expect(pushes).toEqual([])
  } finally { expect(errors).toEqual([]) }
})
