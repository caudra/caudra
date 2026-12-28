import { expect, test, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { PHONE_LAYOUT_PX } from "../src/lib/breakpoints"
import { SMOKE_PROMPT, SMOKE_REPLY } from "./model"
import { appAction } from "./menus"
import { expectSessionList, showProjectList, startSession } from "./actions"
import { sidebar as openSidebar } from "./settings"
import { expectTabCount } from "./tabs"

const exec = promisify(execFile)
const FILE = "notes.txt"
const SEARCH_WORD = "heliotrope"
/** So low that the sidebar's list scrolls. */
const LOW_WINDOW_PX = 420

async function repository(root: string, env: NodeJS.ProcessEnv) {
  await mkdir(root)
  await writeFile(join(root, FILE), "Kept in its scope.\n")
  const git = (...args: string[]) => exec("git", args, { cwd: root, env })
  await git("init", "-b", "main")
  await git("config", "user.name", "Scopes test")
  await git("config", "user.email", "scopes@example.invalid")
  await git("config", "commit.gpgsign", "false")
  await git("add", ".")
  await git("commit", "-m", "test: scope fixture")
}

/** Sends `prompt` in the chat of the session the address names, and waits for the reply. */
async function chat(page: Page, prompt: string) {
  await expect(page).toHaveURL(/\/sessions\//)
  const shown = page.locator(`[data-testid="chat"][data-session-id="${new URL(page.url()).pathname.split("/").at(-1)}"]`)
  const input = shown.getByTestId("prompt")
  await input.fill(prompt)
  await input.press("Enter")
  await expect(shown.getByText(SMOKE_REPLY, { exact: true })).toBeVisible({ timeout: 40_000 })
  await expect(shown).toHaveAttribute("data-busy", "false")
}

test("each project keeps its own tabs, and a session found elsewhere switches to its project", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "this journey uses the desktop sidebar and tabs")
  test.setTimeout(150_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const [first, second] = ["scope-a", "scope-b"].map((name) => `${name}-${info.project.name}`)
  await repository(join(runtime.project, first!), runtime.env)
  await repository(join(runtime.project, second!), runtime.env)
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))

  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, join(runtime.project, second!))
  await chat(page, `${SMOKE_PROMPT} ${SEARCH_WORD}`)
  const found = new URL(page.url()).pathname

  await page.getByTestId("sidebar-buttons").getByRole("button", { name: "New session", exact: true }).click()
  expect(await startSession(page, join(runtime.project, first!))).not.toBe(found)
  await chat(page, SMOKE_PROMPT)

  const tree = page.getByTestId("scope-projects")
  const project = (name: string) => tree.getByTestId("project").filter({ hasText: name })
  const pickIn = async (row: Locator) => {
    await showProjectList(page)
    await row.click()
    await expectSessionList(page)
  }
  const pick = async (name: string) => {
    await pickIn(project(name))
    await expect(project(name)).toHaveAttribute("aria-current", "true")
    await expect(page.getByTestId("scope-label").filter({ visible: true })).toContainText(name)
  }
  const editor = page.getByRole("textbox", { name: `Editor for ${FILE}`, exact: true })

  await pick(first!)
  await page.getByTestId("scope-overview").click()
  await expect(page.getByTestId("home-tab").filter({ visible: true })).toHaveAttribute("aria-selected", "true")
  await page.goto("/?panel=files")
  await page.getByRole("tree", { name: "Worktree files" }).getByRole("treeitem", { name: FILE, exact: true }).click()
  await expect(editor).toBeVisible()
  await pick(first!)
  await expect(editor).toBeVisible()
  await pick(second!)
  await expect(editor).toHaveCount(0)
  await pick(first!)
  await expect(editor).toBeVisible()

  await appAction(page, "Search everything")
  const palette = page.getByRole("dialog", { name: "Go to anything", exact: true })
  await palette.getByRole("combobox").fill(SEARCH_WORD)
  await palette.getByRole("group", { name: "In messages", exact: true }).getByRole("option").first().click()

  await expect(page).toHaveURL((url) => url.pathname === found)
  await expect(page.getByTestId("scope-label").filter({ visible: true })).toContainText(second!)
  await expect(editor).toHaveCount(0)
  const item = tree.getByTestId("project-item").filter({ has: page.getByTestId("project").filter({ hasText: second! }) })
  await showProjectList(page)
  await expect(item.getByTestId("project-branch")).toHaveText("main")
  await expect(item.getByTestId("fold-project")).toHaveCount(0)
  await expect(item.getByTestId("worktree")).toHaveCount(0)
  await expect(project(second!)).toHaveAttribute("aria-current", "true")
  await pickIn(project(second!))
  await expect(project(second!)).toHaveAttribute("aria-current", "true")
  await expect(page.getByTestId("scope-label").filter({ visible: true })).toContainText(second!)
  await expect(editor).toHaveCount(0)
  await expect(page.getByTestId("scope-overview")).toBeVisible()
  await page.getByTestId("scope-graph").click()
  await page.getByTestId("scope-graph").click()
  await expectTabCount(page, scope => scope.getByTestId("graph-tab"), 1)
  await pickIn(tree.getByTestId("all-projects"))
  await expect(tree.getByTestId("all-projects")).toHaveAttribute("aria-current", "true")
  await pickIn(tree.getByTestId("all-projects"))
  await page.getByTestId("scope-graph").click()
  await page.getByTestId("graph-worktree").filter({ hasText: second! }).click()
  await expect(tree.getByTestId("all-projects")).toHaveAttribute("aria-current", "true")
  await expectTabCount(page, scope => scope.getByTestId("graph-tab"), 1)
  expect(errors).toEqual([])
})

test("the project switcher goes back to sessions by keyboard and starts closed after reload", async ({ page }) => {
  const phone = page.viewportSize()!.width < PHONE_LAYOUT_PX
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  const showSidebar = async (): Promise<Page | Locator> => {
    await expect(page.getByTestId("new-session-flow").filter({ visible: true })).toBeVisible()
    if (!phone) return page
    await page.getByRole("button", { name: "Toggle Sidebar", exact: true }).click()
    const sheet = page.getByRole("dialog", { name: "Sidebar", exact: true })
    await expect(sheet).toBeVisible()
    return sheet
  }

  let sidebar = await showSidebar()
  await expectSessionList(sidebar)
  const switcher = sidebar.getByTestId("scope-switcher")
  await switcher.press("Enter")
  await expect(switcher).toHaveAccessibleName(/^Back to sessions/)
  await expect(switcher).toHaveAttribute("aria-expanded", "true")
  await expect(sidebar.getByTestId("scope-projects")).toBeVisible()
  await expect(sidebar.getByTestId("session-search")).toBeHidden()
  await sidebar.getByTestId("all-projects").press("Escape")
  await expect(switcher).toBeFocused()
  await expectSessionList(sidebar)
  await switcher.press("ArrowLeft")
  await expect(switcher).toHaveAttribute("aria-expanded", "true")
  await switcher.press("ArrowRight")
  await expectSessionList(sidebar)
  await switcher.press("Space")
  await expect(switcher).toHaveAttribute("aria-expanded", "true")

  await page.reload()
  sidebar = await showSidebar()
  await expectSessionList(sidebar)
  expect(errors).toEqual([])
})

test("the project switcher and the search box stay where they are while what shows below them changes", async ({ page }) => {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.setViewportSize({ width: page.viewportSize()!.width, height: LOW_WINDOW_PX })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow").filter({ visible: true })).toBeVisible()
  const sidebar = await openSidebar(page)
  const pages = sidebar.getByTestId("space-pages-fold")
  if ((await pages.getAttribute("aria-expanded")) !== "true") await pages.click()
  await expectSessionList(sidebar)
  const switcher = sidebar.getByTestId("scope-switcher")
  const search = sidebar.getByTestId("session-search")
  const tops = () => Promise.all([switcher, search].map(async (shown) => Math.round((await shown.boundingBox())!.y)))
  const scrolled = await sidebar.getByTestId("sidebar-scroller").evaluate((list) => {
    list.scrollTo(0, list.scrollHeight)
    return list.scrollTop
  })
  expect(scrolled).toBeGreaterThan(0)
  const before = await tops()

  await showProjectList(sidebar)
  expect(Math.round((await switcher.boundingBox())!.y)).toBe(before[0]!)
  await switcher.click()
  await expectSessionList(sidebar)
  expect(await tops()).toEqual(before)
  await search.fill(SEARCH_WORD)
  await search.press("Enter")
  await expect(sidebar.getByTestId("matches").or(sidebar.getByTestId("no-matches"))).toBeVisible()
  expect(await tops()).toEqual(before)
})
