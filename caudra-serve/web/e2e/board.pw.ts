import { test, expect, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

const DEFAULT_LANES = ["Backlog", "Todo", "In progress", "Review", "Done"]
const FIRST = "Fix the login form"
const EDITED = "Fix the login form on Safari"
const SECOND = "Write the release notes"
const LABEL = "bug"
const DESCRIPTION = "Safari drops the **cookie**."
const RENAMED = "QA"
const ADDED = "Blocked"
const exec = promisify(execFile)

async function fixture(name: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, name)
  const git = (...args: string[]) => exec("git", args, { cwd: root, env: runtime.env })
  await mkdir(root, { recursive: true })
  await git("init", "-q", "-b", "main")
  await git("config", "user.name", "Ada Lovelace")
  await git("config", "user.email", "ada@example.invalid")
  await git("config", "commit.gpgsign", "false")
  await writeFile(join(root, "README.md"), "# Demo\n")
  await git("add", ".")
  await git("commit", "-q", "-m", "Initial commit")
  return { runtime, root }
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

test("plan work on the board: add, edit, move and archive cards, and rename, add and delete lanes", async ({ page }, info) => {
  test.setTimeout(120_000)
  const { runtime, root } = await fixture(`board-${info.project.name}`)
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  const session = await signIn(page, runtime, root)
  await page.goto(`${session}?panel=changes`)
  await page.getByRole("button", { name: "More Actions…", exact: true }).click()
  await page.getByRole("menuitem", { name: "Open Board", exact: true }).click()
  await expect(page.getByTestId("board-tab")).toHaveAttribute("aria-selected", "true")

  const lane = (name: string) => page.getByRole("region", { name, exact: true })
  const card = (where: Locator, title: string) => where.getByTestId("board-card").filter({ hasText: title })
  const cardMenu = async (where: Locator, title: string, item: string) => {
    await card(where, title).getByRole("button", { name: `Card actions for ${title}`, exact: true }).click()
    await page.getByRole("menuitem", { name: item, exact: true }).click()
  }
  const laneMenu = async (name: string, item: string) => {
    await lane(name).getByRole("button", { name: `Lane actions for ${name}`, exact: true }).click()
    await page.getByRole("menuitem", { name: item, exact: true }).click()
  }
  await expect(page.getByTestId("board-lane")).toHaveCount(DEFAULT_LANES.length)
  for (const name of DEFAULT_LANES) await expect(lane(name)).toBeAttached()

  await lane("Backlog").getByRole("button", { name: "Add card to Backlog", exact: true }).click()
  const title = lane("Backlog").getByRole("textbox", { name: "New card in Backlog", exact: true })
  await title.fill(FIRST)
  await title.press("Enter")
  await expect(card(lane("Backlog"), FIRST)).toBeVisible()
  await expect(title).toHaveValue("")
  await title.fill(SECOND)
  await title.press("Enter")
  await expect(card(lane("Backlog"), SECOND)).toBeVisible()

  await card(lane("Backlog"), FIRST).getByRole("button", { name: FIRST, exact: true }).click()
  const dialog = page.getByRole("dialog", { name: "Edit card", exact: true })
  await dialog.getByRole("textbox", { name: "Title", exact: true }).fill(EDITED)
  await dialog.getByRole("textbox", { name: "Add label", exact: true }).fill(LABEL)
  await dialog.getByRole("textbox", { name: "Add label", exact: true }).press("Enter")
  await expect(dialog.getByRole("button", { name: `Remove label ${LABEL}`, exact: true })).toBeVisible()
  await dialog.getByRole("textbox", { name: "Description", exact: true }).fill(DESCRIPTION)
  await dialog.getByRole("tab", { name: "Preview", exact: true }).click()
  await expect(dialog.getByTestId("card-preview").locator("strong")).toHaveText("cookie")
  await dialog.getByRole("button", { name: "Save", exact: true }).click()
  await expect(dialog).toBeHidden()
  await expect(card(lane("Backlog"), EDITED)).toContainText(LABEL)

  if (info.project.name === "desktop") {
    await card(lane("Backlog"), EDITED).dragTo(lane("Todo").getByRole("list", { name: "Todo cards", exact: true }))
  } else {
    await cardMenu(lane("Backlog"), EDITED, "Move to lane")
    await page.getByRole("menuitem", { name: "Todo", exact: true }).click()
  }
  await expect(card(lane("Todo"), EDITED)).toBeVisible()
  await expect(card(lane("Backlog"), EDITED)).toHaveCount(0)

  await cardMenu(lane("Backlog"), SECOND, "Move to lane")
  await page.getByRole("menuitem", { name: "Review", exact: true }).click()
  await expect(card(lane("Review"), SECOND)).toBeVisible()

  const filter = page.getByRole("textbox", { name: "Filter cards", exact: true })
  await filter.fill("safari")
  await expect(card(lane("Todo"), EDITED)).toBeVisible()
  await expect(card(lane("Review"), SECOND)).toHaveCount(0)
  await filter.fill("")
  await page.getByRole("button", { name: "Filter by label", exact: true }).click()
  await page.getByRole("menuitemcheckbox", { name: LABEL, exact: true }).click()
  await page.keyboard.press("Escape")
  await expect(card(lane("Review"), SECOND)).toHaveCount(0)
  await page.getByRole("button", { name: "Clear filters", exact: true }).click()
  await expect(card(lane("Review"), SECOND)).toBeVisible()

  await laneMenu("Review", "Rename")
  const rename = page.getByRole("textbox", { name: "Rename lane Review", exact: true })
  await rename.fill(RENAMED)
  await rename.press("Enter")
  await expect(lane(RENAMED)).toBeAttached()
  await expect(lane("Review")).toHaveCount(0)

  await page.getByRole("button", { name: "Add lane", exact: true }).click()
  const adding = page.getByRole("dialog", { name: "Add lane", exact: true })
  await adding.getByRole("textbox", { name: "Lane name", exact: true }).fill(ADDED)
  await adding.getByRole("button", { name: "Add Lane", exact: true }).click()
  await expect(lane(ADDED)).toBeAttached()
  await expect(page.getByTestId("board-lane").last()).toHaveAttribute("aria-label", ADDED)

  await laneMenu(RENAMED, "Delete lane…")
  const deleting = page.getByRole("dialog", { name: `Delete lane ${RENAMED}?`, exact: true })
  await expect(deleting).toContainText("It holds 1 card")
  await deleting.getByRole("combobox", { name: "Move cards to", exact: true }).click()
  await page.getByRole("option", { name: "Done", exact: true }).click()
  await deleting.getByRole("button", { name: "Delete Lane", exact: true }).click()
  await expect(lane(RENAMED)).toHaveCount(0)
  await expect(card(lane("Done"), SECOND)).toBeVisible()

  await cardMenu(lane("Done"), SECOND, "Archive")
  await expect(card(lane("Done"), SECOND)).toHaveCount(0)
  const archived = page.getByRole("button", { name: "Show archived", exact: true })
  await archived.click()
  await expect(archived).toHaveAttribute("aria-pressed", "true")
  await expect(card(lane("Done"), SECOND)).toContainText("Archived")
  await cardMenu(lane("Done"), SECOND, "Unarchive")
  await archived.click()
  await expect(card(lane("Done"), SECOND)).toBeVisible()

  await page.getByTestId("board-tab").locator("..").getByTestId("close-tab").click()
  await expect(page.getByTestId("board-tab")).toHaveCount(0)
  expect(errors).toEqual([])
})
