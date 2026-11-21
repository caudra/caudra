import { test, expect, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"
import { hideSidebarSheet, openSettings } from "./settings"
import { appAction } from "./menus"
import { LIVE_SERVICE } from "./live"
import { startSession } from "./actions"

const exec = promisify(execFile)
const FORGEJO_HOST = "forgejo.example.test"
const GITEA_HOST = "gitea.example.test"
const CODEBERG_HOST = "codeberg.org"
const REPO = "octo/hello"
const TITLE = "Add a greeting"
const BODY = "Says hello by name."
const MAIN = "src/main.rs"
const THREAD = "Should this name be configurable?"
const LINE_COMMENT = "Both lines move into the module."
const REVIEW = "Approved after reviewing the diff and checks."
const HEAD = "c0ffee0000000000000000000000000000000007"
const TOKEN = "fixture-token"
const API = "/api/integrations/change-requests/7"
const CONNECTIONS = "/api/integrations/connections"
const RUNS_FORGEJO = "This server runs Forgejo. Connect it as Forgejo"
const RANGE_HINT = "Shift-click another line on this side to select a range."
const ISSUE_TITLE = "Greet people by name"
const ATTACHMENT_ALT = "The greeting in English"
type Runtime = { binary: string; env: Record<string, string>; project: string }

test.skip(LIVE_SERVICE, "This test needs fixture responses")

async function fixture(name: string, host: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8")) as Runtime
  const root = join(runtime.project, `${name}-${test.info().project.name}-${test.info().retry}`)
  const env = { ...runtime.env, GIT_AUTHOR_NAME: "Ada Lovelace", GIT_AUTHOR_EMAIL: "ada@example.invalid", GIT_COMMITTER_NAME: "Ada Lovelace", GIT_COMMITTER_EMAIL: "ada@example.invalid" }
  const git = async (...args: string[]) => exec("git", args, { cwd: root, env })
  await mkdir(join(root, "src"), { recursive: true })
  await git("init", "-q", "-b", "feature")
  await git("config", "commit.gpgsign", "false")
  await git("remote", "add", "origin", `https://${host}/${REPO}.git`)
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

async function openIntegrations(page: Page) {
  await openSettings(page)
  await page.getByTestId("open-integrations").click()
  return page.getByRole("dialog", { name: "Integrations", exact: true })
}

function service(settings: Locator, name: string) {
  return settings.locator("section").filter({ has: settings.page().getByRole("heading", { name, exact: true }) })
}

async function connect(page: Page, section: Locator, host: string | null, status: number) {
  if (host !== null) await section.getByLabel("Host", { exact: true }).fill(host)
  await section.locator('input[type="password"]').fill(TOKEN)
  return write(page, CONNECTIONS, status, () => section.getByRole("button", { name: "Connect", exact: true }).click())
}

/** Disconnects `host`, so the next project's run connects it afresh. */
async function disconnect(page: Page, section: Locator, host: string) {
  const row = section.getByRole("listitem").filter({ hasText: host })
  await row.getByRole("button", { name: `Actions for ${host}`, exact: true }).click()
  await page.getByRole("menuitem", { name: "Disconnect…", exact: true }).click()
  await page.getByRole("alertdialog", { name: `Disconnect ${host}?`, exact: true }).getByRole("button", { name: "Disconnect", exact: true }).click()
  await expect(row).toHaveCount(0)
}

async function closeIntegrations(page: Page, settings: Locator) {
  await settings.getByRole("button", { name: "Close", exact: true }).click()
  await hideSidebarSheet(page)
}

async function openRequest(page: Page, session: string) {
  await page.goto(`${session}?panel=changes`)
  await page.getByRole("button", { name: new RegExp(`^#7 ${TITLE}`) }).filter({ visible: true }).click()
  await expect(page.getByRole("heading", { name: `#7 ${TITLE}`, exact: true }).filter({ visible: true })).toBeVisible()
  return (name: string) => page.getByRole("navigation", { name: "Pull request sections", exact: true }).filter({ visible: true }).getByRole("button", { name, exact: true })
}

async function mainDiff(page: Page, section: (name: string) => Locator) {
  await section("Files").click()
  await page.getByRole("button", { name: new RegExp(`^${MAIN} `) }).filter({ visible: true }).click()
  const diff = page.getByRole("region", { name: `Diff for ${MAIN}`, exact: true }).filter({ visible: true })
  await expect(diff).toContainText("greeting::hello")
  await expect(diff).toContainText(THREAD)
  return diff
}

/** Picks a new-side line from the keyboard, as a phone's line buttons can overlap their neighbours. */
async function pickLine(page: Page, diff: Locator, line: number, key: "Enter" | "Shift+Enter") {
  await diff.getByRole("button", { name: `Comment on line ${line} (new side)`, exact: true }).focus()
  await page.keyboard.press(key)
}

test("connects Forgejo, reviews a range of #7 and merges it, and shows issue #3 with its attachment", async ({ page }) => {
  test.setTimeout(120_000)
  const { runtime, root } = await fixture("forgejo-review", FORGEJO_HOST)
  const session = await signIn(page, runtime, root)
  let settings = await openIntegrations(page)
  const gitea = service(settings, "Gitea")
  await gitea.getByRole("button", { name: "Add connection", exact: true }).click()
  const refused = await connect(page, gitea, FORGEJO_HOST, 400)
  expect(refused).toEqual({ integration: "gitea", host: FORGEJO_HOST, source: "token", fields: { token: TOKEN } })
  await expect(gitea.getByRole("alert")).toHaveText(RUNS_FORGEJO)
  const forgejo = service(settings, "Forgejo")
  await forgejo.getByRole("button", { name: "Add connection", exact: true }).click()
  await forgejo.getByLabel("Host", { exact: true }).fill(FORGEJO_HOST)
  await expect(forgejo.getByRole("link", { name: "Create a token", exact: true })).toHaveAttribute("href", `https://${FORGEJO_HOST}/user/settings/applications`)
  const connection = await connect(page, forgejo, FORGEJO_HOST, 201)
  expect(connection).toEqual({ integration: "forgejo", host: FORGEJO_HOST, source: "token", fields: { token: TOKEN } })
  await closeIntegrations(page, settings)

  const section = await openRequest(page, session)
  await expect(page.getByText(BODY, { exact: true }).filter({ visible: true })).toBeVisible()
  await section("Checks").click()
  await expect(page.getByRole("link", { name: /ci \/ build/ }).filter({ visible: true })).toHaveAttribute("href", `https://${FORGEJO_HOST}/${REPO}/actions/runs/31/jobs/0`)
  const diff = await mainDiff(page, section)
  await pickLine(page, diff, 3, "Enter")
  await pickLine(page, diff, 4, "Shift+Enter")
  const draft = diff.locator('[data-line-widget="draft-editor"][data-side="new"][data-line="4"]')
  await expect(draft).toContainText(`${MAIN}:3-4 (new side)`)
  await expect(draft).toContainText(RANGE_HINT)
  await draft.getByLabel("Comment", { exact: true }).fill(LINE_COMMENT)
  await draft.getByRole("button", { name: "Add draft comment", exact: true }).click()
  await section("Conversation").click()
  await page.getByLabel("Verdict", { exact: true }).filter({ visible: true }).selectOption("approve")
  await page.getByLabel("Review summary", { exact: true }).filter({ visible: true }).fill(REVIEW)
  const review = await write(page, `${API}/reviews`, 201, () => page.getByRole("button", { name: "Submit review", exact: true }).filter({ visible: true }).click())
  expect(review).toEqual({ verdict: "approve", body: REVIEW, comments: [{ path: MAIN, line: 4, start_line: 3, side: "new", body: LINE_COMMENT }] })
  await page.getByLabel("Merge method", { exact: true }).filter({ visible: true }).selectOption("merge")
  await page.getByRole("button", { name: "Merge options", exact: true }).filter({ visible: true }).click()
  await page.getByRole("menuitem", { name: "Merge now", exact: true }).click()
  const confirmation = page.getByRole("alertdialog", { name: "Merge pull request?", exact: true })
  await confirmation.getByRole("button", { name: "Merge", exact: true }).click()
  const merged = await write(page, `${API}/merge`, 204, () => confirmation.getByRole("button", { name: "Confirm merge?", exact: true }).click())
  expect(merged.method).toBe("merge")
  expect(merged.expected_head_sha).toBe(HEAD)
  await expect(confirmation).not.toBeVisible()

  await appAction(page, "Search everything")
  const palette = page.getByRole("dialog", { name: "Go to anything", exact: true })
  await palette.getByRole("combobox").fill(">Find an issue")
  await palette.getByRole("option", { name: "Find an issue", exact: true }).click()
  const issues = page.getByRole("dialog", { name: "Find an issue", exact: true })
  const selected = issues.getByRole("combobox", { name: "Connection", exact: true })
  const option = await selected.locator("option").filter({ hasText: FORGEJO_HOST }).getAttribute("value")
  expect(option).not.toBeNull()
  await selected.selectOption(option!)
  await issues.getByRole("option", { name: new RegExp(`^${REPO}#3: ${ISSUE_TITLE}`) }).click()
  await expect(issues.getByRole("heading", { name: `${REPO}#3: ${ISSUE_TITLE}`, exact: true })).toBeVisible()
  await expect(issues.getByText("Names come from the command line.", { exact: true })).toBeVisible()
  const image = issues.getByRole("img", { name: ATTACHMENT_ALT, exact: true })
  await issues.getByText("The greeting on screen:", { exact: true }).scrollIntoViewIfNeeded()
  await expect(image).toHaveAttribute("src", /^\/remote-media\//)
  await expect.poll(() => image.evaluate(image => (image as HTMLImageElement).naturalWidth)).toBeGreaterThan(0)
  await page.keyboard.press("Escape")
  await expect(issues).not.toBeVisible()

  settings = await openIntegrations(page)
  await disconnect(page, service(settings, "Forgejo"), FORGEJO_HOST)
  await closeIntegrations(page, settings)
})

test("connects Codeberg without a host and drafts single-line comments on Gitea", async ({ page }) => {
  test.setTimeout(120_000)
  const { runtime, root } = await fixture("gitea-review", GITEA_HOST)
  const session = await signIn(page, runtime, root)
  let settings = await openIntegrations(page)
  const codeberg = service(settings, "Codeberg")
  await codeberg.getByRole("button", { name: "Add connection", exact: true }).click()
  await expect(codeberg.getByText(`Connects to ${CODEBERG_HOST}`, { exact: true })).toBeVisible()
  await expect(codeberg.getByLabel("Host", { exact: true })).toHaveCount(0)
  await expect(codeberg.getByRole("link", { name: "Create a token", exact: true })).toHaveAttribute("href", `https://${CODEBERG_HOST}/user/settings/applications`)
  const made = await connect(page, codeberg, null, 201)
  expect(made).toEqual({ integration: "codeberg", host: CODEBERG_HOST, source: "token", fields: { token: TOKEN } })
  await expect(codeberg.getByRole("listitem").filter({ hasText: CODEBERG_HOST })).toBeVisible()
  const gitea = service(settings, "Gitea")
  await gitea.getByRole("button", { name: "Add connection", exact: true }).click()
  await connect(page, gitea, GITEA_HOST, 201)
  await closeIntegrations(page, settings)

  const section = await openRequest(page, session)
  const diff = await mainDiff(page, section)
  await pickLine(page, diff, 4, "Enter")
  await pickLine(page, diff, 3, "Shift+Enter")
  const draft = diff.locator('[data-line-widget="draft-editor"][data-side="new"][data-line="3"]')
  await expect(draft).toContainText(`${MAIN}:3 (new side)`)
  await expect(draft).not.toContainText(RANGE_HINT)
  await draft.getByRole("button", { name: "Cancel", exact: true }).click()
  await expect(draft).toHaveCount(0)

  settings = await openIntegrations(page)
  await disconnect(page, service(settings, "Codeberg"), CODEBERG_HOST)
  await disconnect(page, service(settings, "Gitea"), GITEA_HOST)
  await closeIntegrations(page, settings)
})
