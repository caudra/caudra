import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"
import { hideSidebarSheet, openSettings } from "./settings"
import { LIVE_SERVICE } from "./live"
import { appAction } from "./menus"
import { addedToast, addToSession, startSession } from "./actions"
import { chooseTab } from "./tabs"

const exec = promisify(execFile)
const HOST = "gitlab.example.test"
const REPO = "octo/hello"
const TITLE = "Add a greeting"
const BODY = "Says hello by name."
const MAIN = "src/main.rs"
const LOGO = "assets/logo.png"
const THREAD = "Should this name be configurable?"
const LINE_COMMENT = "Looks good"
const REVIEW = "Approved after reviewing the diff and checks."
const HEAD = "c0ffee0000000000000000000000000000000007"
const TOKEN = "fixture-token"
const API = "/api/integrations/change-requests/7"
const ISSUE_TITLE = "Greet people by name"
type Runtime = { binary: string; env: Record<string, string>; project: string }

test.skip(LIVE_SERVICE, "This test needs fixture responses")

async function fixture() {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8")) as Runtime
  const root = join(runtime.project, `gitlab-review-${test.info().project.name}-${test.info().retry}`)
  const env = { ...runtime.env, GIT_AUTHOR_NAME: "Ada Lovelace", GIT_AUTHOR_EMAIL: "ada@example.invalid", GIT_COMMITTER_NAME: "Ada Lovelace", GIT_COMMITTER_EMAIL: "ada@example.invalid" }
  const git = async (...args: string[]) => exec("git", args, { cwd: root, env })
  await mkdir(join(root, "src"), { recursive: true })
  await git("init", "-q", "-b", "feature")
  await git("config", "commit.gpgsign", "false")
  await git("remote", "add", "origin", `https://${HOST}/${REPO}.git`)
  await writeFile(join(root, MAIN), 'fn main() {\n    println!("Hello, world!");\n}\n')
  await git("add", MAIN)
  await git("commit", "-q", "-m", "Add greeting")
  return { runtime, root }
}

async function signIn(page: Page, runtime: Runtime, root: string) {
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, root)
  return new URL(page.url()).pathname
}

async function write(page: Page, path: string, status: number, action: () => Promise<unknown>) {
  const [response] = await Promise.all([
    page.waitForResponse(response => new URL(response.url()).pathname === path && response.request().method() === "POST"),
    action(),
  ])
  expect(response.status(), `POST ${path}`).toBe(status)
  return response.request().postDataJSON()
}

test("connects GitLab, reviews and merges !7, and finds repository issue #3", async ({ page }) => {
  test.setTimeout(120_000)
  const { runtime, root } = await fixture()
  const session = await signIn(page, runtime, root)
  await openSettings(page)
  await page.getByTestId("open-integrations").click()
  const settings = page.getByRole("main")
  const service = settings.locator("section").filter({ has: page.getByRole("heading", { name: "GitLab", exact: true }) })
  await service.getByRole("button", { name: "Add connection", exact: true }).click()
  await expect(service.getByRole("radio", { name: "Use this machine's glab login", exact: true })).toBeVisible()
  await service.getByRole("radio", { name: "Token", exact: true }).check()
  await service.getByLabel("Host", { exact: true }).fill(HOST)
  await expect(service.getByRole("link", { name: "Create a token", exact: true })).toHaveAttribute("href", `https://${HOST}/-/user_settings/personal_access_tokens?name=Caudra&scopes=api`)
  await service.locator('input[type="password"]').fill(TOKEN)
  const connection = await write(page, "/api/integrations/connections", 201, () => service.getByRole("button", { name: "Connect", exact: true }).click())
  expect(connection).toEqual({ integration: "gitlab", host: HOST, source: "token", fields: { token: TOKEN } })
  await page.getByTestId("leave-fleet").click()
  await hideSidebarSheet(page)
  await page.goto(`${session}?panel=changes`)
  await page.getByRole("button", { name: new RegExp(`^!7 ${TITLE}`) }).filter({ visible: true }).click()
  const requestTab = page.getByRole("tab", { name: `!7 ${TITLE}`, exact: true }).filter({ visible: true })
  await expect(requestTab).toHaveAttribute("aria-selected", "true")
  await expect(page.getByRole("heading", { name: `!7 ${TITLE}`, exact: true }).filter({ visible: true })).toBeVisible()
  await expect(page.getByText(BODY, { exact: true }).filter({ visible: true })).toBeVisible()
  await addToSession(page).click()
  await expect(addedToast(page, "MR !7")).toBeVisible()
  await expect(page.getByTestId("attachment-chip").filter({ visible: true, hasText: "MR !7" })).toHaveCount(1)
  await chooseTab(page, (scope) => scope.getByRole("tab", { name: `!7 ${TITLE}`, exact: true }))
  await expect(requestTab).toHaveAttribute("aria-selected", "true")

  const section = (name: string) => page.getByRole("navigation", { name: "Merge request sections", exact: true }).filter({ visible: true }).getByRole("button", { name, exact: true })
  await section("Checks").click()
  await expect(page.getByRole("link", { name: /compile/ }).filter({ visible: true })).toHaveAttribute("href", `https://${HOST}/${REPO}/-/jobs/901`)
  await expect(page.getByRole("link", { name: /unit/ }).filter({ visible: true })).toHaveCount(1)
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
  await page.getByRole("button", { name: "About viewed files", exact: true }).filter({ visible: true }).focus()
  await expect(page.getByRole("tooltip")).toContainText("Caudra keeps these marks. GitLab does not show them.")
  const main = page.getByRole("button", { name: new RegExp(`^${MAIN} `) }).filter({ visible: true })
  await main.click()
  const diff = page.getByRole("region", { name: `Diff for ${MAIN}`, exact: true }).filter({ visible: true })
  await expect(diff).toContainText("greeting::hello")
  await expect(diff).toContainText(THREAD)
  await diff.getByRole("button", { name: "Comment on line 4 (new side)", exact: true }).click()
  const draft = diff.locator('[data-line-widget="draft-editor"][data-side="new"][data-line="4"]')
  await draft.getByLabel("Comment", { exact: true }).fill(LINE_COMMENT)
  await draft.getByRole("button", { name: "Add draft comment", exact: true }).click()
  await section("Conversation").click()
  const comment = page.getByLabel("Conversation comment", { exact: true }).filter({ visible: true })
  await comment.fill("!")
  const suggestions = page.getByRole("listbox", { name: "Markdown suggestions", exact: true })
  await expect(suggestions.getByRole("option", { name: /^!7 / })).toBeVisible()
  await expect(suggestions.getByRole("option", { name: /^!13 / })).toContainText("draft")
  await suggestions.getByRole("option", { name: /^!7 / }).click()
  await expect(comment).toHaveValue("!7 ")
  await comment.fill("@char")
  await expect(suggestions.getByRole("option", { name: /charles/ })).toBeVisible()
  await comment.press("Enter")
  await expect(comment).toHaveValue("@charles ")
  await comment.fill("")
  const verdict = page.getByLabel("Verdict", { exact: true }).filter({ visible: true })
  await expect(verdict.locator('option[value="request_changes"]')).toHaveCount(1)
  await verdict.selectOption("approve")
  await page.getByLabel("Review summary", { exact: true }).filter({ visible: true }).fill(REVIEW)
  const review = await write(page, `${API}/reviews`, 201, () => page.getByRole("button", { name: "Submit review", exact: true }).filter({ visible: true }).click())
  expect(review).toEqual({ verdict: "approve", body: REVIEW, comments: [{ path: MAIN, line: 4, start_line: null, side: "new", body: LINE_COMMENT }] })
  await page.getByLabel("Merge method", { exact: true }).filter({ visible: true }).selectOption("merge")
  await page.getByRole("button", { name: "Merge options", exact: true }).filter({ visible: true }).click()
  await page.getByRole("menuitem", { name: "Merge now", exact: true }).click()
  const confirmation = page.getByRole("alertdialog", { name: "Merge merge request?", exact: true })
  const merged = await write(page, `${API}/merge`, 204, () => confirmation.getByRole("button", { name: "Merge", exact: true }).click())
  expect(merged.method).toBe("merge")
  expect(merged.expected_head_sha).toBe(HEAD)
  await expect(confirmation).not.toBeVisible()

  await appAction(page, "Search everything")
  const palette = page.getByRole("dialog", { name: "Go to anything", exact: true })
  await palette.getByRole("combobox").fill(">Find an issue")
  await palette.getByRole("option", { name: "Find an issue", exact: true }).click()
  const issues = page.getByRole("dialog", { name: "Find an issue", exact: true })
  const selected = issues.getByRole("combobox", { name: "Connection", exact: true })
  const option = await selected.locator("option").filter({ hasText: HOST }).getAttribute("value")
  expect(option).not.toBeNull()
  await selected.selectOption(option!)
  await issues.getByRole("option", { name: new RegExp(`^${REPO}#3: ${ISSUE_TITLE}`) }).click()
  await expect(issues.getByRole("heading", { name: `${REPO}#3: ${ISSUE_TITLE}`, exact: true })).toBeVisible()
  await expect(issues.getByText("The greeting is too general.", { exact: true })).toBeVisible()
})
