import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"
import { hideSidebarSheet, openManage } from "./settings"
import { LIVE_SERVICE } from "./live"
import { appAction } from "./menus"
import { CHANGE_REQUEST_COMPOSED } from "./model"
import { addToSession, openPlacePicker, startSession } from "./actions"

const exec = promisify(execFile)
const TITLE = "Move the greeting into its own module"
const MAIN = "src/main.rs"
const GREETING = "src/greeting.rs"
const LOGO = "assets/logo.png"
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
const EDITED_TITLE = "Move the greeting into a reusable module"
const LABEL = "bug"
const REVIEWER = "grace"

test.skip(LIVE_SERVICE, "The server answers from a live service, not from fixtures, while a live spec runs")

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
  await startSession(page, cwd)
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
    await openManage(page)
    await page.getByTestId("open-integrations").click()
    const settings = page.getByRole("main")
    await expect(settings).toBeVisible()
    const service = settings.locator("section").filter({ has: page.getByRole("heading", { name: "GitHub", exact: true }) })
    await service.getByRole("button", { name: "Add connection", exact: true }).click()
    await service.getByRole("radio", { name: "Token", exact: true }).check()
    await service.locator('input[type="password"]').fill(TOKEN)
    await write(page, "/api/integrations/connections", "POST", 201, () => service.getByRole("button", { name: "Connect", exact: true }).click())
    await expect(service.getByText("ada", { exact: true })).toBeVisible()
    await expect(service.getByText("Connected", { exact: true })).toBeVisible()
    await page.getByTestId("leave-fleet").click()
    await hideSidebarSheet(page)

    await page.goto(`${session}?panel=changes`)
    const chip = page.getByRole("button", { name: new RegExp(`^#7 ${TITLE}`) }).filter({ visible: true })
    await expect(chip).toBeVisible()
    await chip.click()
    await expect(page.getByRole("tab", { name: `#7 ${TITLE}`, exact: true }).filter({ visible: true })).toHaveAttribute("aria-selected", "true")
    await expect(page.getByRole("heading", { name: `#7 ${TITLE}`, exact: true }).filter({ visible: true })).toBeVisible()
    await expect(page.getByText(BODY, { exact: true }).filter({ visible: true })).toBeVisible()

    await page.getByRole("button", { name: "Add a reaction", exact: true }).filter({ visible: true }).first().click()
    const reaction = await write(page, `${API}/reactions`, "PUT", 204, () => page.getByRole("button", { name: "Rocket", exact: true }).click())
    expect(reaction).toEqual({ subject: null, reaction: "rocket", on: true })
    await expect(page.getByRole("button", { name: /^Rocket, / }).filter({ visible: true }).first()).toHaveAttribute("aria-pressed", "true")

    await page.getByRole("button", { name: "Edit title", exact: true }).filter({ visible: true }).click()
    await page.getByRole("textbox", { name: "Title", exact: true }).fill(EDITED_TITLE)
    const titleEdit = await write(page, API, "PATCH", 204, () => page.getByRole("textbox", { name: "Title", exact: true }).press("Enter"))
    expect(titleEdit).toEqual({ title: EDITED_TITLE, body: null })
    await expect(page.getByRole("heading", { name: `#7 ${EDITED_TITLE}`, exact: true }).filter({ visible: true })).toBeVisible()

    await page.getByRole("button", { name: "Change labels", exact: true }).filter({ visible: true }).click()
    await page.getByRole("combobox", { name: "Search labels", exact: true }).fill(LABEL)
    const labels = await write(page, `${API}/labels`, "POST", 204, () => page.getByRole("option", { name: LABEL, exact: true }).click())
    expect(labels).toEqual({ add: [LABEL], remove: [] })
    await expect(page.getByRole("option", { name: LABEL, exact: true })).toHaveAttribute("aria-selected", "true")
    await page.getByRole("combobox", { name: "Search labels", exact: true }).press("Escape")

    await page.getByRole("button", { name: "Change reviewers", exact: true }).filter({ visible: true }).click()
    await page.getByRole("combobox", { name: "Search people with access", exact: true }).fill(REVIEWER)
    const reviewers = await write(page, `${API}/reviewers`, "POST", 204, () => page.getByRole("option", { name: new RegExp(`^${REVIEWER}`) }).click())
    expect(reviewers).toEqual({ add: [{ login: REVIEWER, team: false }], remove: [] })
    await page.getByRole("combobox", { name: "Search people with access", exact: true }).press("Escape")

    const update = await write(page, `${API}/update-branch`, "POST", 204, () => page.getByRole("button", { name: "Update branch", exact: true }).filter({ visible: true }).click())
    expect(update).toEqual({ method: "merge", expected_head_sha: "c0ffee0000000000000000000000000000000007" })
    await page.getByLabel("Merge method", { exact: true }).filter({ visible: true }).selectOption("squash")
    await page.getByRole("button", { name: "Merge options", exact: true }).filter({ visible: true }).click()
    const auto = await write(page, `${API}/auto-merge`, "PUT", 204, () => page.getByRole("menuitem", { name: "Enable auto-merge", exact: true }).click())
    expect(auto).toEqual({ method: "squash", expected_head_sha: "c0ffee0000000000000000000000000000000007" })

    const section = (name: string) => page.getByRole("navigation", { name: "Pull request sections" }).filter({ visible: true }).getByRole("button", { name, exact: true })
    await section("Checks").click()
    await expect(page.getByRole("link", { name: "build", exact: true }).filter({ visible: true })).toBeVisible()
    await expect(page.getByRole("link", { name: "test", exact: true }).filter({ visible: true })).toBeVisible()

    await section("Files").click()
    const logo = page.getByRole("button", { name: /^assets\/logo\.png modified/ }).filter({ visible: true })
    await logo.click()
    const binary = logo.locator("xpath=ancestor::section[1]")
    await expect(binary.getByRole("group", { name: "Binary file", exact: true })).toContainText("73 bytes → 72 bytes")
    const modes = binary.getByRole("radiogroup", { name: "Diff view", exact: true })
    const views = binary.getByRole("radiogroup", { name: "Image view", exact: true })
    await expect(views.getByRole("radio", { name: "Highlight", exact: true })).toHaveAttribute("aria-checked", "true")
    await expect(binary.getByRole("figure", { name: "Highlight", exact: true })).toContainText("pixels changed")
    await views.getByText("2-up", { exact: true }).click()
    for (const side of ["Before", "After"]) {
      const image = binary.getByRole("img", { name: `${side}: ${LOGO}`, exact: true })
      await expect(image).toBeVisible()
      await expect.poll(() => image.evaluate(image => (image as HTMLImageElement).naturalWidth)).toBe(4)
    }
    await views.getByText("Swipe", { exact: true }).click()
    await expect(binary.getByRole("slider")).toBeVisible()
    await modes.getByText("Hex", { exact: true }).click()
    const hex = binary.getByRole("grid", { name: `After: ${LOGO}`, exact: true })
    for (const [offset, byte] of ["89", "50", "4E", "47"].entries()) await expect(hex.locator(`[data-column="hex"][data-offset="${offset}"]`)).toHaveText(byte)
    await logo.click()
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

    const viewed = await write(page, `${API}/viewed`, "PUT", 204, () => page.getByRole("checkbox", { name: `Viewed ${MAIN}`, exact: true }).check())
    expect(viewed).toEqual({ paths: [MAIN], viewed: true })
    await expect(main).toHaveAttribute("aria-expanded", "false")
    await expect(page.getByRole("checkbox", { name: `Viewed ${MAIN}`, exact: true })).toBeChecked()

    await section("Conversation").click()
    const comment = page.getByLabel("Conversation comment", { exact: true }).filter({ visible: true })
    await comment.fill("#7")
    const suggestions = page.getByRole("listbox", { name: "Markdown suggestions", exact: true })
    await expect(suggestions.getByRole("option").first()).toContainText("#7")
    await comment.press("Enter")
    await expect(comment).toHaveValue("#7 ")
    await comment.fill("@gra")
    await expect(suggestions.getByRole("option", { name: /grace/ })).toBeVisible()
    await suggestions.getByRole("option", { name: /grace/ }).click()
    await expect(comment).toHaveValue("@grace ")
    await comment.fill(COMMENT)
    await write(page, `${API}/comments`, "POST", 201, () => page.getByRole("button", { name: "Post comment", exact: true }).filter({ visible: true }).click())
    await page.getByLabel("Verdict", { exact: true }).filter({ visible: true }).selectOption("approve")
    await page.getByLabel("Review summary", { exact: true }).filter({ visible: true }).fill(REVIEW)
    const review = await write(page, `${API}/reviews`, "POST", 201, () => page.getByRole("button", { name: "Submit review", exact: true }).filter({ visible: true }).click())
    expect(review).toEqual({ verdict: "approve", body: REVIEW, comments: [{ path: MAIN, line: 4, start_line: null, side: "new", body: LINE_COMMENT }] })

    await page.getByLabel("Merge method", { exact: true }).filter({ visible: true }).selectOption("squash")
    await page.getByRole("button", { name: "Merge options", exact: true }).filter({ visible: true }).click()
    await page.getByRole("menuitem", { name: "Merge now", exact: true }).click()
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

test("deletes a closed request's branch and opens a revert for a merged request", async ({ page }, info) => {
  test.setTimeout(120_000)
  const { runtime, root } = await fixture(`branch-actions-${info.project.name}`)
  const session = await signIn(page, runtime, root)
  await openManage(page)
  await page.getByTestId("open-integrations").click()
  const settings = page.getByRole("main")
  const service = settings.locator("section").filter({ has: page.getByRole("heading", { name: "GitHub", exact: true }) })
  await service.getByRole("button", { name: "Add connection", exact: true }).click()
  await service.getByRole("radio", { name: "Token", exact: true }).check()
  await service.locator('input[type="password"]').fill(TOKEN)
  await write(page, "/api/integrations/connections", "POST", 201, () => service.getByRole("button", { name: "Connect", exact: true }).click())
  await page.getByTestId("leave-fleet").click()
  await hideSidebarSheet(page)

  const openFromList = async (number: number) => {
    await page.goto(`${session}?panel=changes`)
    const section = page.getByRole("button", { name: "Pull requests", exact: true }).filter({ visible: true })
    if (await section.getAttribute("aria-expanded") === "false") await section.click()
    await page.getByRole("combobox", { name: "Pull request state", exact: true }).filter({ visible: true }).selectOption("all")
    const [response] = await Promise.all([
      page.waitForResponse(response => new URL(response.url()).pathname === `/api/integrations/change-requests/${number}` && response.request().method() === "GET"),
      page.getByRole("button", { name: new RegExp(`^#${number} `) }).filter({ visible: true }).click(),
    ])
    expect(response.status()).toBe(200)
    return await response.json() as { head_ref: string; head_sha: string }
  }
  const closed = await openFromList(8)
  await page.getByRole("button", { name: "More actions", exact: true }).filter({ visible: true }).click()
  await page.getByRole("menuitem", { name: `Delete branch ${closed.head_ref}`, exact: true }).click()
  const deleting = page.getByRole("alertdialog", { name: `Delete branch ${closed.head_ref}?`, exact: true })
  await expect(deleting).toContainText(`This deletes ${closed.head_ref} from octo/hello. Local branches and worktrees do not change.`)
  const [deletion] = await Promise.all([
    page.waitForResponse(response => new URL(response.url()).pathname === "/api/integrations/change-requests/8/branch" && response.request().method() === "DELETE"),
    deleting.getByRole("button", { name: "Delete branch", exact: true }).click(),
  ])
  expect(deletion.status()).toBe(204)
  expect(new URL(deletion.url()).searchParams.get("expected_head_sha")).toBe(closed.head_sha)
  await expect(page.getByText("Branch deleted", { exact: true })).toBeVisible()

  await openFromList(9)
  await page.getByRole("button", { name: "More actions", exact: true }).filter({ visible: true }).click()
  await page.getByRole("menuitem", { name: "Revert changes", exact: true }).click()
  const reverting = page.getByRole("alertdialog", { name: "Revert changes?", exact: true })
  await write(page, "/api/integrations/change-requests/9/revert", "POST", 201, () => reverting.getByRole("button", { name: "Revert", exact: true }).click())
  const notice = page.locator("[data-sonner-toast]").filter({ hasText: "Revert pull request opened" })
  await notice.getByRole("button", { name: "Open PR", exact: true }).click()
  await expect(page.getByRole("heading", { name: /^#10 / }).filter({ visible: true })).toBeVisible()
})

test("the palette opens repository search, filters by label, loads more and opens a request", async ({ page }, info) => {
  test.setTimeout(120_000)
  const { runtime, root } = await fixture(`request-search-${info.project.name}`)
  const session = await signIn(page, runtime, root)
  await openManage(page)
  await page.getByTestId("open-integrations").click()
  const settings = page.getByRole("main")
  const service = settings.locator("section").filter({ has: page.getByRole("heading", { name: "GitHub", exact: true }) })
  await service.getByRole("button", { name: "Add connection", exact: true }).click()
  await service.getByRole("radio", { name: "Token", exact: true }).check()
  await service.locator('input[type="password"]').fill(TOKEN)
  await write(page, "/api/integrations/connections", "POST", 201, () => service.getByRole("button", { name: "Connect", exact: true }).click())
  await page.getByTestId("leave-fleet").click()
  await hideSidebarSheet(page)
  await page.goto(`${session}?panel=changes`)
  await appAction(page, "Search everything")
  const palette = page.getByRole("dialog", { name: "Go to anything", exact: true })
  await palette.getByRole("combobox").fill(">Pull requests")
  await palette.getByRole("option", { name: "Pull requests", exact: true }).click()
  const search = page.getByRole("region", { name: "Pull requests", exact: true }).filter({ visible: true })
  await expect(search.getByRole("combobox", { name: "Repository scope", exact: true })).toHaveValue(JSON.stringify({ host: "github.com", repo: "octo/hello" }))
  const response = page.waitForResponse(response => new URL(response.url()).pathname === "/api/integrations/change-requests/search" && response.request().postDataJSON()?.labels?.includes(LABEL))
  await search.getByRole("textbox", { name: "Search pull requests", exact: true }).fill(`label:${LABEL}`)
  await search.getByRole("textbox", { name: "Search pull requests", exact: true }).press("Enter")
  expect((await response).status()).toBe(200)
  const more = page.waitForResponse(response => new URL(response.url()).pathname === "/api/integrations/change-requests/search" && response.request().postDataJSON()?.cursor != null)
  await search.getByRole("button", { name: "Load more pull requests", exact: true }).click()
  expect((await more).status()).toBe(200)
  await search.getByRole("button", { name: new RegExp(`#7 ${TITLE}`) }).click()
  await expect(page.getByRole("heading", { name: `#7 ${TITLE}`, exact: true }).filter({ visible: true })).toBeVisible()
})

test("connects an issue tracker, attaches an issue and switches to repository issues", async ({ page }, info) => {
  test.setTimeout(120_000)
  const { runtime, root } = await fixture(`issues-${info.project.name}`)
  const errors: string[] = []
  const foreignMedia: string[] = []
  page.on("request", request => { if (/^(?:.*\.)?github(?:usercontent)?\.com$/.test(new URL(request.url()).hostname)) foreignMedia.push(request.resourceType()) })
  page.on("pageerror", error => errors.push(error.message))
  try {
    const session = await signIn(page, runtime, root)
    await openManage(page)
    await page.getByTestId("open-integrations").click()
    const settings = page.getByRole("main")
    const tracker = settings.locator("section").filter({ has: page.getByRole("heading", { name: "Jira", exact: true }) })
    await tracker.getByRole("button", { name: "Add connection", exact: true }).click()
    await tracker.getByLabel("Site", { exact: true }).fill(ISSUE_SITE)
    await tracker.locator('input[name="field:email"]').fill("ada@acme.example")
    await tracker.locator('input[type="password"]').fill(TOKEN)
    await write(page, "/api/integrations/connections", "POST", 201, () => tracker.getByRole("button", { name: "Connect", exact: true }).click())
    await expect(tracker.getByText("Connected", { exact: true })).toBeVisible()
    const forge = settings.locator("section").filter({ has: page.getByRole("heading", { name: "GitHub", exact: true }) })
    await forge.getByRole("button", { name: "Add connection", exact: true }).click()
    await forge.getByRole("radio", { name: "Token", exact: true }).check()
    await forge.locator('input[type="password"]').fill(TOKEN)
    await write(page, "/api/integrations/connections", "POST", 201, () => forge.getByRole("button", { name: "Connect", exact: true }).click())
    await page.getByTestId("leave-fleet").click()
    await hideSidebarSheet(page)

    await page.goto(`${session}?panel=changes`)
    await page.getByRole("button", { name: "More Actions…", exact: true }).filter({ visible: true }).click()
    await page.getByRole("menuitem", { name: "Find an issue", exact: true }).click()
    const picker = page.getByRole("dialog", { name: "Find an issue", exact: true })
    const connection = picker.getByLabel("Connection", { exact: true })
    const siteOption = await connection.locator("option").filter({ hasText: ISSUE_SITE }).getAttribute("value")
    await connection.selectOption(siteOption!)
    await picker.getByRole("option", { name: new RegExp(`^${ISSUE_TITLE}`) }).click()
    await expect(picker.getByRole("heading", { name: ISSUE_TITLE, exact: true })).toBeVisible()
    await expect(picker.locator("pre")).toContainText(ISSUE_CODE)
    await addToSession(picker).click()
    await expect(picker).not.toBeVisible()
    await expect(page.getByTestId("attachment-chip").filter({ visible: true })).toContainText("ACME-1")

    await appAction(page, "Search everything")
    const palette = page.getByRole("dialog", { name: "Go to anything", exact: true })
    await palette.getByRole("combobox").fill(">Find an issue")
    await palette.getByRole("option", { name: "Find an issue", exact: true }).click()
    await expect(connection).toHaveValue(siteOption!)
    const forgeOption = await connection.locator("option").filter({ hasText: "github.com" }).getAttribute("value")
    await connection.selectOption(forgeOption!)
    await picker.getByRole("option", { name: new RegExp(`^${GITHUB_ISSUE}`) }).click()
    await expect(picker.getByRole("heading", { name: GITHUB_ISSUE, exact: true })).toBeVisible()
    const image = picker.getByRole("img", { name: "The greeting in English", exact: true })
    await picker.getByText("The greeting on screen:", { exact: true }).scrollIntoViewIfNeeded()
    await expect(image).toHaveAttribute("src", /^\/remote-media\//)
    await expect.poll(() => image.evaluate(image => (image as HTMLImageElement).naturalWidth)).toBeGreaterThan(0)
    const video = picker.locator("video")
    await picker.getByText("A recording of it:", { exact: true }).scrollIntoViewIfNeeded()
    await expect(video).toHaveAttribute("src", /^\/remote-media\//)
    await expect(video).toHaveAttribute("preload", "metadata")
    await expect.poll(() => video.evaluate(video => (video as HTMLVideoElement).readyState)).toBeGreaterThanOrEqual(1)
    expect(foreignMedia).toEqual([])
    await picker.getByRole("button", { name: "Start a session", exact: true }).click()
    const starter = picker.getByTestId("new-session-flow")
    await starter.getByTestId("starter-prompt").fill(COMMENT)
    const chip = starter.getByTestId("place-chip")
    const places = await openPlacePicker(chip)
    await places.getByRole("searchbox").press("Escape")
    await expect(chip).toHaveAttribute("aria-expanded", "false")
    if (info.project.name === "desktop") await expect(chip).toBeFocused()
    await starter.getByRole("button", { name: "Start session", exact: true }).click()
    await expect(picker).not.toBeVisible()
    const chat = page.getByTestId("chat").filter({ visible: true })
    await expect(chat.getByTestId("attachment-chip")).toContainText("octo/hello#3")
    await expect(chat.getByTestId("prompt")).toHaveValue(COMMENT)
    await expect(chat.getByTestId("user-message")).toHaveCount(0)
  } finally {
    expect(errors).toEqual([])
  }
})

test("creates a pull request from a published branch with commit prefills and generated text", async ({ page }, info) => {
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
    await openManage(page)
    await page.getByTestId("open-integrations").click()
    const settings = page.getByRole("main")
    const service = settings.locator("section").filter({ has: page.getByRole("heading", { name: "GitHub", exact: true }) })
    await service.getByRole("button", { name: "Add connection", exact: true }).click()
    await service.getByRole("radio", { name: "Token", exact: true }).check()
    await service.locator('input[type="password"]').fill(TOKEN)
    await write(page, "/api/integrations/connections", "POST", 201, () => service.getByRole("button", { name: "Connect", exact: true }).click())
    await page.getByTestId("leave-fleet").click()
    await hideSidebarSheet(page)
    await page.goto(`${session}?panel=changes`)
    await page.getByRole("button", { name: "Create pull request", exact: true }).filter({ visible: true }).click()
    const dialog = page.getByRole("dialog", { name: "Create pull request", exact: true })
    await expect(dialog.getByRole("textbox", { name: "Base branch", exact: true })).toHaveValue("main")
    await expect(dialog.getByRole("textbox", { name: "Title", exact: true })).toHaveValue(CREATE_TITLE)
    await expect(dialog.getByRole("textbox", { name: "Description", exact: true })).toHaveValue(CREATE_BODY)
    await dialog.getByRole("button", { name: "Generate", exact: true }).click()
    await expect(dialog.getByRole("textbox", { name: "Title", exact: true })).toHaveValue(CHANGE_REQUEST_COMPOSED.title)
    await expect(dialog.getByRole("textbox", { name: "Description", exact: true })).toHaveValue(CHANGE_REQUEST_COMPOSED.body)
    const create = dialog.locator('[data-slot="dialog-footer"]').getByRole("button", { name: "Create pull request", exact: true })
    const request = await write(page, "/api/integrations/change-requests", "POST", 201, () => create.click())
    expect(request).toEqual({ head: "feature2", base: "main", ...CHANGE_REQUEST_COMPOSED, draft: false })
    await expect(dialog).not.toBeVisible()
    await expect(page.getByRole("tab", { name: /^#8(?:\s|$)/ }).filter({ visible: true })).toHaveAttribute("aria-selected", "true")
    expect(pushes).toEqual([])
  } finally { expect(errors).toEqual([]) }
})
