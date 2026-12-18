import { expect, test, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, realpath, writeFile } from "node:fs/promises"
import { basename, join } from "node:path"
import { promisify } from "node:util"

import { choosePlace, startSession, startSessionIn } from "./actions"
import { appAction } from "./menus"
import { SMOKE_PROMPT, SMOKE_REPLY } from "./model"
import { closeTabList, expectTabCount, openTabActions, tabsOf } from "./tabs"

const exec = promisify(execFile)
const ALL_PROJECTS = "All projects"
const BRANCH = "main"
const OPEN_HOME = "Open Home"
const SEARCH = "Search everything"
const SHOW_ALL = "Show all"
const CARD = "Write the release checklist"
const REPLY_TIMEOUT = 40_000
const SESSION_PATH = /\/sessions\/[^/?]+/

type Runtime = { binary: string; env: Record<string, string>; project: string }

async function fixture(name: string, summary: string) {
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, name)
  const git = (...args: string[]) => exec("git", args, { cwd: root, env: runtime.env })
  await mkdir(root, { recursive: true })
  await git("init", "-q", "-b", "main")
  await git("config", "user.name", "Ada Lovelace")
  await git("config", "user.email", "ada@example.invalid")
  await git("config", "commit.gpgsign", "false")
  await writeFile(join(root, "README.md"), `# ${name}\n`)
  await git("add", ".")
  await git("commit", "-q", "-m", summary)
  return { runtime, root }
}

async function signIn(page: Page, runtime: Runtime) {
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
}

const shownHome = (page: Page) => page.getByTestId("home-page").filter({ visible: true })
const chatOf = (page: Page, session: string) => page.locator(`[data-testid="chat"][data-session-id="${session}"]`)
const sessionOf = (path: string) => path.split("/").at(-1)!

/** Closes the tab `find` locates, which a phone reaches through the list of every tab. */
async function closeTab(page: Page, find: (scope: Page | Locator) => Locator) {
  await find(await tabsOf(page)).locator("..").getByTestId("close-tab").click()
  await closeTabList(page)
  await expect(find(page)).toHaveCount(0)
}

/** Opens Home's folded section `testId`. */
async function unfold(home: Locator, testId: string) {
  const section = home.getByTestId(testId)
  await section.locator("summary").click()
  await expect(section).toHaveAttribute("open", "")
}

async function paletteAction(page: Page, action: string) {
  await appAction(page, SEARCH)
  const search = page.getByRole("combobox", { name: SEARCH })
  await search.fill(`>${action}`)
  await page.getByRole("option", { name: action, exact: true }).click()
  await expect(search).not.toBeVisible()
}

async function waitForReply(page: Page, session: string) {
  await expect(chatOf(page, session).getByText(SMOKE_REPLY, { exact: true })).toBeVisible({ timeout: REPLY_TIMEOUT })
  await expect(chatOf(page, session)).toHaveAttribute("data-busy", "false")
}

test("the starter keeps long names and large text inside a narrow pane", async ({ page }, info) => {
  const phone = info.project.name === "phone"
  const { runtime, root } = await fixture(`starter-${info.project.name}-${"long-project-name-".repeat(4)}`, "Check the starter layout")
  await signIn(page, runtime)
  await startSession(page, root)
  await appAction(page, "New session")
  const starter = page.getByTestId("new-session-flow").filter({ visible: true })
  await expect(starter.getByTestId("place-chip")).toHaveAttribute("title", root)
  if (!phone) {
    await openTabActions(page)
    await page.getByRole("menuitem", { name: "Split right", exact: true }).click()
    await expect(page.getByTestId("center-pane")).toHaveCount(2)
  }
  await page.setViewportSize({ width: phone ? 360 : 1060, height: 800 })
  await page.evaluate(() => { document.documentElement.style.fontSize = "125%" })
  await starter.getByTestId("starter-prompt").fill(`${CARD}\n`.repeat(50))
  await starter.getByRole("button", { name: "New worktree", exact: true }).click()
  await expect(starter.getByTestId("new-session")).toBeInViewport({ ratio: 1 })
  await expect(starter.getByRole("button", { name: /Worktree settings/ })).toBeInViewport({ ratio: 1 })
  expect(await starter.evaluate(element => element.scrollWidth <= element.clientWidth)).toBe(true)
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-narrow-starter.png`), animations: "disabled" })
})

test("a branch collision keeps the prompt and checkout intact until the user chooses another name", async ({ page }, info) => {
  const { runtime, root } = await fixture(`worktree-review-${info.project.name}`, "Start review")
  const git = (...args: string[]) => exec("git", args, { cwd: root, env: runtime.env }).then(({ stdout }) => stdout)
  const branch = "feature/checkout"
  await git("branch", branch)
  const before = await git("worktree", "list", "--porcelain")
  await signIn(page, runtime)
  const flow = await choosePlace(shownHome(page), root)
  const prompt = flow.getByTestId("starter-prompt")
  await prompt.fill(SMOKE_PROMPT)
  const fresh = flow.getByRole("button", { name: "New worktree", exact: true })
  await fresh.click()
  const settings = flow.getByRole("button", { name: /Worktree settings/ })
  await settings.click()
  const dialog = page.getByRole("dialog", { name: "New worktree" })
  await dialog.getByLabel("New branch").fill(branch)
  await dialog.getByRole("button", { name: "Done" }).click()
  await expect(settings).toBeVisible()
  expect(await git("worktree", "list", "--porcelain")).toBe(before)
  await flow.getByTestId("new-session").click()
  await expect(flow.getByRole("alert")).toContainText(branch)
  await expect(prompt).toHaveValue(SMOKE_PROMPT)
  expect(await git("worktree", "list", "--porcelain")).toBe(before)
  await settings.click()
  await dialog.getByLabel("New branch").fill("")
  await dialog.getByRole("button", { name: "Done" }).click()
  await flow.getByTestId("new-session").click()
  await page.waitForURL(url => SESSION_PATH.test(url.pathname))
  await waitForReply(page, sessionOf(new URL(page.url()).pathname))
  expect((await git("worktree", "list", "--porcelain")).match(/^worktree /gm)).toHaveLength(2)
})

test("Home opens first, starts a session from its prompt beside itself, can't be closed, and the palette brings it back", async ({ page }, info) => {
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const { runtime, root } = await fixture(`home-start-${info.project.name}`, "Start Home")
  await signIn(page, runtime)
  const home = shownHome(page)
  await expect(home.getByRole("heading", { level: 1 })).toHaveText(ALL_PROJECTS)
  await expect(home.getByTestId("home-create")).toBeVisible()
  await expectTabCount(page, (scope) => scope.getByTestId("home-tab"), 1)

  const flow = await choosePlace(home, root)
  const starter = flow.getByTestId("starter-prompt")
  await starter.fill(SMOKE_PROMPT)
  if (info.project.name === "phone") {
    await starter.press("Enter")
    await expect(starter).toHaveValue(`${SMOKE_PROMPT}\n`)
    await flow.getByTestId("new-session").click()
  } else await starter.press("Enter")
  await page.waitForURL((url) => SESSION_PATH.test(url.pathname))
  const session = sessionOf(new URL(page.url()).pathname)
  await expect(chatOf(page, session).getByTestId("user-message").filter({ hasText: SMOKE_PROMPT })).toBeVisible()
  await waitForReply(page, session)
  const chatTab = (scope: Page | Locator) => scope.locator(`[data-testid="chat-tab"][data-session-id="${session}"]`)
  await expectTabCount(page, chatTab, 1)
  await expectTabCount(page, (scope) => scope.getByTestId("home-tab"), 1)

  const homeTab = (await tabsOf(page)).getByTestId("home-tab").locator("..")
  await expect(homeTab.getByTestId("close-tab")).toHaveCount(0)
  await expect(homeTab.getByTestId("unpin-tab")).toHaveCount(0)
  await closeTabList(page)

  await paletteAction(page, OPEN_HOME)
  await expect(home).toBeVisible()
  await expectTabCount(page, (scope) => scope.getByTestId("home-tab"), 1)
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-home.png`), animations: "disabled" })

  await closeTab(page, chatTab)
  await expect(home).toBeVisible()
  await expectTabCount(page, (scope) => scope.getByTestId("home-tab"), 1)
  expect(errors).toEqual([])
})

test("Home's rows open a session, a commit and a board card in tabs, and a project row scopes it", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "the rows open the same tabs on a phone")
  test.setTimeout(150_000)
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const commit = `Scope Home to its project ${info.project.name}`
  const picked = await fixture(`home-rows-a-${info.project.name}`, commit)
  const other = await fixture(`home-rows-b-${info.project.name}`, "Elsewhere")
  const pickedRoot = await realpath(picked.root)
  await signIn(page, picked.runtime)
  const home = shownHome(page)
  const homeTab = page.getByTestId("home-tab")

  const elsewhere = sessionOf(await startSession(page, other.root, SMOKE_PROMPT))
  await waitForReply(page, elsewhere)
  await homeTab.click()
  const session = sessionOf(await startSessionIn(page, home, picked.root, SMOKE_PROMPT))
  await waitForReply(page, session)
  await homeTab.click()

  const place = home.locator(`[data-testid="home-place"][data-root="${pickedRoot}"]`)
  const placesSection = home.getByTestId("home-places")
  if (!(await place.isVisible())) await placesSection.getByRole("button", { name: SHOW_ALL, exact: true }).click()
  await place.getByRole("button").first().click()
  await expect(home.getByRole("heading", { level: 1 })).toContainText(basename(pickedRoot))
  await expect(home.getByTestId("home-branch")).toHaveText(BRANCH)
  await expect(placesSection).toHaveCount(0)
  const row = (id: string) => home.locator(`[data-testid="home-session"][data-session-id="${id}"]`)
  await expect(home.getByTestId("home-resume").locator(`[data-session-id="${session}"]`)).toBeVisible()
  await expect(row(elsewhere)).toHaveCount(0)

  await row(session).getByRole("button").first().click()
  await expect(page.locator(`[data-testid="chat-tab"][data-session-id="${session}"]`)).toHaveAttribute("aria-selected", "true")
  await expect(homeTab).toHaveCount(1)

  await homeTab.click()
  await home.getByTestId("home-commit").filter({ hasText: commit }).click()
  await expect(page.getByTestId("commit-tab")).toHaveAttribute("aria-selected", "true")

  await homeTab.click()
  await home.getByTestId("home-scope-board").click()
  await expect(page.getByTestId("board-tab")).toHaveAttribute("aria-selected", "true")
  const backlog = page.getByRole("region", { name: "Backlog", exact: true }).filter({ visible: true })
  await backlog.getByRole("button", { name: "Add card to Backlog", exact: true }).click()
  await backlog.getByRole("textbox", { name: "New card in Backlog", exact: true }).fill(CARD)
  await backlog.getByRole("textbox", { name: "New card in Backlog", exact: true }).press("Enter")
  await expect(backlog.getByTestId("board-card").filter({ hasText: CARD })).toBeVisible()
  await closeTab(page, (scope) => scope.getByTestId("board-tab"))

  await homeTab.click()
  await unfold(home, "home-cards")
  await home.getByTestId("home-card").filter({ hasText: CARD }).getByRole("button").first().click()
  await expect(page.getByTestId("board-tab")).toHaveAttribute("aria-selected", "true")
  const dialog = page.getByRole("dialog", { name: "Edit card", exact: true })
  await expect(dialog.getByRole("textbox", { name: "Title", exact: true })).toHaveValue(CARD)
  await dialog.getByRole("button", { name: "Cancel", exact: true }).click()
  await expect(dialog).toBeHidden()
  await expect(homeTab).toHaveCount(1)
  expect(errors).toEqual([])
})
