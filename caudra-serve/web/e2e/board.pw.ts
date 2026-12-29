import { test, expect, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, realpath, writeFile } from "node:fs/promises"
import { basename, join } from "node:path"
import { promisify } from "node:util"

import { UNSCRIPTED_REPLY } from "./model"
import { chooseTab, closeTabList, tabsOf } from "./tabs"
import { showProjectList, startSession, unfold } from "./actions"

const DEFAULT_LANES = ["Backlog", "Todo", "In progress", "Review", "Done"]
const FIRST = "Fix the login form"
const EDITED = "Fix the login form on Safari"
const SECOND = "Write the release notes"
const LABEL = "bug"
const BULK_LABEL = "release"
const DESCRIPTION = "Safari drops the **cookie**."
const LONG_DESCRIPTION = Array.from({ length: 200 }, (_, line) => `Step ${line + 1}`).join("\n")
const WHEEL_STEP_PX = 600
const WHEEL_INTERVAL_MS = 300
const RENAMED = "QA"
const ADDED = "Blocked"
const PINNED = "Add the login form"
const LINKED_PROMPT = "Note what the login form needs."
const CHANGE_REQUEST = "https://github.com/team/app/pull/12"
const REPLY_TIMEOUT = 30_000
/** The server tells the page a new session is saved within a poll or two. */
const LINK_TIMEOUT = 15_000
const BRANCH = "login"
const SAVE_CHANGES = "Save changes to this card?"
const DEVICE_TOKEN = "caudra-device-token"
const START_IN_NEW_WORKTREE = "Start in new worktree"
const NEW_WORKTREE = "New worktree"
const START_AND_SEND = "Start and send"
const FRESH_PROMPT = "Fix the login form in its own checkout."
const UNCOMMITTED = "notes.txt"
const exec = promisify(execFile)

/** What a session started from the card `id` is asked after the card's text, on the default lanes. */
const keepCurrent = (id: string) =>
  `Keep board card \`${id}\` current with the \`board\` module of the \`code\` tool: move it to "In progress" when you start and to "Review" when you finish. Never move it to a done lane.`

/** The id of the card `card` shows, a prefixed board card id. */
async function cardId(card: Locator): Promise<string> {
  const id = await card.getAttribute("data-card-id")
  expect(id).toMatch(/^card_/)
  return id!
}

/** Closes the tab with test id `testId`, which a phone reaches through the list of every tab. */
async function closeTab(page: Page, testId: string) {
  await (await tabsOf(page)).getByTestId(testId).locator("..").getByTestId("close-tab").click()
  await closeTabList(page)
  await expect(page.getByTestId(testId)).toHaveCount(0)
}

/** Opens the board's Filters popover, which holds the labels, session, working and archived criteria. A toast slides in
 * over its button, and a click at that moment would end on the toast. */
async function openFilters(page: Page) {
  await expect(page.locator("[data-sonner-toast]")).toHaveCount(0)
  await page.getByTestId("board-toolbar").filter({ visible: true }).getByRole("button", { name: /^Filters/ }).click()
}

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
  await startSession(page, cwd)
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
  const labels = dialog.getByRole("combobox", { name: "Add label", exact: true })
  const suggestions = page.getByRole("listbox", { name: "Label suggestions", exact: true })
  const removeLabel = dialog.getByRole("button", { name: `Remove label ${LABEL}`, exact: true })
  await labels.fill(LABEL)
  await labels.press("Enter")
  await expect(removeLabel).toBeVisible()
  await dialog.getByRole("textbox", { name: "Description", exact: true }).fill(DESCRIPTION)
  await expect(dialog.getByTestId("card-description").locator(".cm-editor .cm-lineNumbers")).toBeVisible()
  await dialog.getByRole("tab", { name: "Preview", exact: true }).click()
  await expect(dialog.getByTestId("card-preview").locator("strong")).toHaveText("cookie")
  await dialog.getByRole("button", { name: "Save", exact: true }).click()
  await expect(dialog).toBeHidden()
  await expect(card(lane("Backlog"), EDITED)).toContainText(LABEL)

  await card(lane("Backlog"), SECOND).getByRole("button", { name: SECOND, exact: true }).click()
  await labels.click()
  await suggestions.getByRole("option", { name: LABEL, exact: true }).click()
  await expect(removeLabel).toBeVisible()
  await expect(suggestions).toBeHidden()
  await removeLabel.click()
  await labels.fill(LABEL.slice(0, 2).toUpperCase())
  await expect(suggestions.getByRole("option", { name: LABEL, exact: true })).toBeVisible()
  await labels.press("Escape")
  await expect(suggestions).toBeHidden()
  await expect(dialog).toBeVisible()
  await labels.press("ArrowDown")
  await labels.press("Enter")
  await expect(removeLabel).toBeVisible()
  const asking = page.getByRole("dialog", { name: SAVE_CHANGES, exact: true })
  await dialog.getByRole("button", { name: "Cancel", exact: true }).click()
  await asking.getByRole("button", { name: "Cancel", exact: true }).click()
  await expect(asking).toBeHidden()
  await expect(removeLabel).toBeVisible()
  await page.keyboard.press("Escape")
  await asking.getByRole("button", { name: "Don't save", exact: true }).click()
  await expect(dialog).toBeHidden()
  await expect(card(lane("Backlog"), SECOND)).not.toContainText(LABEL)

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
  await openFilters(page)
  const labelToggle = page.getByRole("group", { name: /^Filter by label/ }).getByRole("button", { name: LABEL, exact: true })
  await labelToggle.click()
  await expect(labelToggle).toHaveAttribute("aria-pressed", "true")
  await expect(card(lane("Review"), SECOND)).toHaveCount(0)
  await page.getByRole("button", { name: "Reset filters", exact: true }).click()
  await page.keyboard.press("Escape")
  await expect(card(lane("Review"), SECOND)).toBeVisible()

  await page.context().grantPermissions(["clipboard-read", "clipboard-write"])
  const clipboard = () => page.evaluate(() => navigator.clipboard.readText())
  await cardMenu(lane("Todo"), EDITED, "Copy as Markdown")
  const copiedCard = `## ${EDITED}\n\nLane: Todo · Labels: ${LABEL}\n\n${DESCRIPTION}\n`
  await expect.poll(clipboard).toBe(copiedCard)
  await page.evaluate(() => navigator.clipboard.writeText(""))
  await card(lane("Todo"), EDITED).getByRole("button", { name: `${EDITED} ${LABEL}`, exact: true }).click()
  await dialog.getByRole("button", { name: "Copy as Markdown", exact: true }).click()
  await expect.poll(clipboard).toBe(copiedCard)
  await expect(page.locator("[data-sonner-toast]").filter({ hasText: "Copied 5 lines" }).first()).toBeVisible()
  await dialog.getByRole("button", { name: "Cancel", exact: true }).click()
  await expect(dialog).toBeHidden()
  await filter.fill("safari")
  await page.getByRole("button", { name: "Export", exact: true }).click()
  await page.getByRole("menuitem", { name: "Copy as Markdown", exact: true }).click()
  await expect.poll(clipboard).toBe(`# ${basename(root)} board\n\nFiltered: query "safari"\n\n## Todo (1)\n\n- **${EDITED}** [${LABEL}]\n\n  ${DESCRIPTION}\n`)
  const download = page.waitForEvent("download")
  await page.getByRole("button", { name: "Export", exact: true }).click()
  await page.getByRole("menuitem", { name: "Download as Markdown", exact: true }).click()
  expect((await download).suggestedFilename()).toBe(`${basename(root)}-board.md`)
  await filter.fill("")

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

  await card(lane("Done"), SECOND).getByRole("button", { name: SECOND, exact: true }).click()
  await dialog.getByRole("button", { name: "Card actions", exact: true }).click()
  await page.getByRole("menuitem", { name: "Archive", exact: true }).click()
  await expect(dialog).toBeHidden()
  await expect(card(lane("Done"), SECOND)).toHaveCount(0)
  const archived = page.getByRole("button", { name: "Show archived", exact: true })
  await openFilters(page)
  await archived.click()
  await expect(archived).toHaveAttribute("aria-pressed", "true")
  await page.keyboard.press("Escape")
  await expect(card(lane("Done"), SECOND)).toContainText("Archived")
  await cardMenu(lane("Done"), SECOND, "Unarchive")
  await openFilters(page)
  await archived.click()
  await page.keyboard.press("Escape")
  await expect(card(lane("Done"), SECOND)).toBeVisible()

  await card(lane("Done"), SECOND).getByRole("button", { name: SECOND, exact: true }).click()
  await dialog.getByRole("textbox", { name: "Description", exact: true }).fill(LONG_DESCRIPTION)
  const editor = dialog.getByTestId("card-description").locator(".cm-scroller")
  const cap = await page.evaluate(() => Math.min(24 * parseFloat(getComputedStyle(document.documentElement).fontSize), 0.45 * innerHeight))
  expect((await editor.boundingBox())!.height).toBeLessThanOrEqual(cap + 1)
  const body = dialog.locator("[data-slot=dialog-body]")
  const commits = dialog.getByRole("region", { name: "Commits", exact: true })
  if (info.project.name === "desktop") {
    await editor.hover()
    await editor.evaluate(element => element.scrollTo({ top: element.scrollHeight }))
    await expect.poll(async () => {
      await page.mouse.wheel(0, WHEEL_STEP_PX)
      return body.evaluate(element => element.scrollTop)
    }, { intervals: [WHEEL_INTERVAL_MS] }).toBeGreaterThan(0)
  } else {
    await commits.scrollIntoViewIfNeeded()
  }
  await expect(commits).toBeInViewport()
  await expect(dialog.getByRole("button", { name: "Save", exact: true })).toBeInViewport()
  await dialog.getByRole("button", { name: "Cancel", exact: true }).click()
  await asking.getByRole("button", { name: "Don't save", exact: true }).click()
  await expect(dialog).toBeHidden()

  const selectCard = (where: Locator, title: string) => card(where, title).getByRole("checkbox", { name: `Select ${title}`, exact: true }).click()
  const bar = page.getByRole("toolbar", { name: "Selected cards", exact: true })
  const barAction = (name: string) => bar.getByRole("button", { name, exact: true })
  await selectCard(lane("Todo"), EDITED)
  if (info.project.name === "desktop") {
    await card(lane("Done"), SECOND).getByRole("button", { name: SECOND, exact: true }).click({ modifiers: ["ControlOrMeta"] })
  } else {
    await selectCard(lane("Done"), SECOND)
  }
  await expect(dialog).toBeHidden()
  await expect(bar).toContainText("2 selected")
  await expect(page.locator("[data-card-id][data-selected]")).toHaveCount(2)

  await barAction("Move to").click()
  await page.getByRole("menuitem", { name: "Backlog", exact: true }).click()
  await expect(card(lane("Backlog"), EDITED)).toBeVisible()
  await expect(card(lane("Backlog"), SECOND)).toBeVisible()
  await expect(bar).toContainText("2 selected")

  await barAction("Labels").click()
  await page.getByRole("menuitem", { name: "Add label", exact: true }).click()
  await page.getByRole("menuitem", { name: "New label…", exact: true }).click()
  const labelling = page.getByRole("dialog", { name: "Add label", exact: true })
  await labelling.getByRole("textbox", { name: "Label", exact: true }).fill(BULK_LABEL)
  await labelling.locator('button[type="submit"]').click()
  await expect(card(lane("Backlog"), EDITED)).toContainText(BULK_LABEL)
  await expect(card(lane("Backlog"), SECOND)).toContainText(BULK_LABEL)

  await barAction("Copy as Markdown").click()
  await expect.poll(clipboard).toContain(`## ${EDITED}\n`)
  await expect.poll(clipboard).toContain(`## ${SECOND}\n`)

  await barAction("Archive").click()
  await expect(bar).toBeHidden()
  await expect(lane("Backlog").getByTestId("board-card")).toHaveCount(0)
  await openFilters(page)
  await archived.click()
  await page.keyboard.press("Escape")
  await laneMenu("Backlog", "Select all cards")
  await expect(bar).toContainText("2 selected")
  await barAction("Unarchive").click()
  await expect(card(lane("Backlog"), EDITED)).not.toContainText("Archived")
  await expect(card(lane("Backlog"), SECOND)).not.toContainText("Archived")

  await page.keyboard.press("Escape")
  await expect(bar).toBeHidden()
  await laneMenu("Backlog", "Select all cards")
  await barAction("Delete…").click()
  const deletingCards = page.getByRole("dialog", { name: "Delete 2 cards?", exact: true })
  await deletingCards.getByRole("button", { name: "Delete Cards", exact: true }).click()
  await expect(deletingCards).toBeHidden()
  await expect(page.getByTestId("board-card")).toHaveCount(0)
  await expect(bar).toBeHidden()

  await closeTab(page, "board-tab")
  expect(errors).toEqual([])
})

test("link a session and a commit to a card, follow the links both ways, and start a session from the card", async ({ page }, info) => {
  test.setTimeout(180_000)
  const { runtime, root } = await fixture(`board-links-${info.project.name}`)
  const git = (...args: string[]) => exec("git", args, { cwd: root, env: runtime.env })
  await writeFile(join(root, "login.ts"), "export const login = true\n")
  await git("add", ".")
  await git("commit", "-q", "-m", PINNED)
  const commit = (await git("rev-parse", "HEAD")).stdout.trim()
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  const session = await signIn(page, runtime, root)
  await page.getByTestId("prompt").fill(LINKED_PROMPT)
  await page.getByTestId("send").click()
  await expect(page.getByText(UNSCRIPTED_REPLY, { exact: true }).first()).toBeVisible({ timeout: REPLY_TIMEOUT })

  await page.goto(`${session}?panel=changes`)
  await page.getByRole("button", { name: "More Actions…", exact: true }).click()
  await page.getByRole("menuitem", { name: "Open Board", exact: true }).click()
  const backlog = page.getByRole("region", { name: "Backlog", exact: true })
  await backlog.getByRole("button", { name: "Add card to Backlog", exact: true }).click()
  await backlog.getByRole("textbox", { name: "New card in Backlog", exact: true }).fill(FIRST)
  await backlog.getByRole("textbox", { name: "New card in Backlog", exact: true }).press("Enter")
  const card = backlog.getByTestId("board-card").filter({ hasText: FIRST })
  await card.getByRole("button", { name: FIRST, exact: true }).click()
  const dialog = page.getByRole("dialog", { name: "Edit card", exact: true })
  const description = dialog.getByRole("textbox", { name: "Description", exact: true })
  await description.fill(DESCRIPTION)
  await description.press("Escape")
  await page.getByRole("dialog", { name: SAVE_CHANGES, exact: true }).getByRole("button", { name: "Save", exact: true }).click()
  await expect(dialog).toBeHidden()

  await card.getByRole("button", { name: FIRST, exact: true }).click()
  await expect(description).toHaveText(DESCRIPTION)
  const sessions = dialog.getByRole("region", { name: "Sessions", exact: true })
  await sessions.getByRole("button", { name: "Link session…", exact: true }).click()
  await page.getByRole("list", { name: "Sessions", exact: true }).getByRole("button").first().click()
  await expect(sessions).toContainText("Linked")
  await dialog.getByRole("combobox", { name: "Reference kind", exact: true }).click()
  await page.getByRole("option", { name: "Change request", exact: true }).click()
  await dialog.getByRole("textbox", { name: "Add change request", exact: true }).fill(CHANGE_REQUEST)
  await dialog.getByRole("textbox", { name: "Add change request", exact: true }).press("Enter")
  await expect(dialog.getByRole("list", { name: "References", exact: true })).toContainText(CHANGE_REQUEST)
  await expect(dialog).toBeVisible()

  await sessions.getByRole("button", { name: /^Open session / }).click()
  await expect(dialog).toBeHidden()
  const chips = page.getByTestId("session-cards").filter({ visible: true })
  await expect(chips).toContainText(FIRST)
  await chips.getByRole("button", { name: `Open card ${FIRST}`, exact: true }).click()
  await expect(page.getByTestId("board-tab")).toHaveAttribute("aria-selected", "true")
  await expect(dialog.getByRole("textbox", { name: "Title", exact: true })).toHaveValue(FIRST)

  await dialog.getByRole("button", { name: "Cancel", exact: true }).click()
  await expect(dialog).toBeHidden()

  await backlog.getByRole("button", { name: "Add card to Backlog", exact: true }).click()
  await backlog.getByRole("textbox", { name: "New card in Backlog", exact: true }).fill(SECOND)
  await backlog.getByRole("textbox", { name: "New card in Backlog", exact: true }).press("Enter")
  const unlinked = backlog.getByTestId("board-card").filter({ hasText: SECOND })
  await expect(unlinked).toBeVisible()
  await openFilters(page)
  await page.getByRole("button", { name: "Filter by session", exact: true }).click()
  await page.getByRole("menuitemcheckbox").first().click()
  await expect(unlinked).toBeHidden()
  await expect(card).toBeVisible()
  await page.getByRole("button", { name: "Reset filters", exact: true }).click()
  await page.keyboard.press("Escape")
  await expect(unlinked).toBeVisible()

  const id = await cardId(card)
  await card.getByRole("button", { name: `Card actions for ${FIRST}`, exact: true }).click()
  await page.getByRole("menuitem", { name: "Start session", exact: true }).click()
  const starter = page.getByTestId("new-session-flow").filter({ visible: true })
  await expect(starter.getByTestId("starter-prompt")).toHaveValue(`${FIRST}\n\n${DESCRIPTION}\n\n${keepCurrent(id)}`)
  await starter.getByTestId("new-session").click()
  await expect(page.getByTestId("chat").filter({ visible: true }).getByTestId("user-message").filter({ hasText: FIRST })).toBeVisible()
  await expect(page.getByTestId("chat").filter({ visible: true }).getByText(UNSCRIPTED_REPLY, { exact: true }).first()).toBeVisible({ timeout: REPLY_TIMEOUT })
  await expect(page.getByTestId("session-cards").filter({ visible: true })).toContainText(FIRST, { timeout: LINK_TIMEOUT })

  await page.goto(`${session}?panel=changes`)
  await page.getByRole("button", { name: "More Actions…", exact: true }).click()
  await page.getByRole("menuitem", { name: "Open Graph", exact: true }).click()
  const commits = page.getByRole("grid", { name: "Commits", exact: true })
  await commits.getByRole("row", { name: PINNED, exact: true }).click()
  await commits.focus()
  await page.keyboard.press("Enter")
  const header = page.locator('header[aria-label="Commit"]').filter({ visible: true })
  await expect(header).toContainText(commit)
  await header.getByRole("button", { name: "Link to card…", exact: true }).click()
  const picker = page.getByRole("dialog", { name: "Link commit to card", exact: true })
  await picker.getByRole("button", { name: new RegExp(`^${FIRST}`) }).click()
  await expect(picker).toBeHidden()
  await header.getByRole("button", { name: `Open card ${FIRST}`, exact: true }).click()
  await expect(dialog.getByRole("region", { name: "Commits", exact: true }).getByRole("button", { name: `Open commit ${commit.slice(0, 7)}`, exact: true })).toBeVisible()
  await expect(sessions).toContainText("Started from this card")
  await dialog.getByRole("button", { name: "Cancel", exact: true }).click()
  await expect(dialog).toBeHidden()

  if (info.project.name === "desktop") {
    await page.getByTestId("graph-tab").click()
    await commits.getByRole("row", { name: PINNED, exact: true }).click()
    await expect(page.getByRole("region", { name: "Commit details", exact: true }).getByRole("button", { name: `Open card ${FIRST}`, exact: true })).toBeVisible()
    await page.goto(`${session}?panel=changes`)
    await page.getByRole("tree", { name: "Commit graph", exact: true }).getByRole("treeitem", { name: PINNED, exact: true }).hover()
    await expect(page.getByTestId("commit-cards").filter({ visible: true })).toContainText(FIRST)
  }

  const phone = info.project.name === "phone"
  const linkCount = (count: number) => card.getByRole("button", { name: `${FIRST} ${count} linked sessions`, exact: true })
  await chooseTab(page, (scope) => scope.getByTestId("board-tab"))
  await expect(linkCount(2)).toBeVisible()
  if (phone) await page.getByRole("button", { name: "Toggle Sidebar", exact: true }).click()
  const linkedRow = page.locator(`[data-testid="session-row"][data-session-id="${session.split("/").at(-1)}"]`)
  await linkedRow.locator("..").getByRole("button", { name: /^Actions for / }).click()
  await page.getByRole("menuitem", { name: "Delete…", exact: true }).click()
  await page.getByTestId("confirm-delete-session").click()
  await expect(linkedRow).toHaveCount(0)
  if (phone) await page.keyboard.press("Escape")
  await chooseTab(page, (scope) => scope.getByTestId("board-tab"))
  await linkCount(1).click()
  await expect(sessions.getByRole("button", { name: /^Open session / })).toHaveCount(1)
  await expect(sessions).toContainText("Started from this card")
  await dialog.getByRole("button", { name: "Cancel", exact: true }).click()
  await expect(dialog).toBeHidden()

  for (const tab of ["board-tab", "graph-tab", "commit-tab"]) await closeTab(page, tab)
  expect(errors).toEqual([])
})

type ListedProject = { worktrees: { root: string; sessions: { id: string; cwd: string }[] }[] | null }

/** Sends `init` to the server's own `/api/n/self/projects` as the signed-in page. */
function projectsRequest<T>(page: Page, init: { method?: string; body?: string } = {}): Promise<T> {
  return page.evaluate(async ({ key, init }) => {
    const response = await fetch("/api/n/self/projects", { ...init, headers: { Authorization: `Bearer ${localStorage.getItem(key)}`, "Content-Type": "application/json" } })
    if (!response.ok) throw new Error(`projects answered ${response.status}`)
    return response.json()
  }, { key: DEVICE_TOKEN, init })
}

async function openWorktreeBoard(page: Page, phone: boolean, root: string) {
  if (phone) await page.getByRole("button", { name: "Toggle Sidebar", exact: true }).click()
  const project = (await showProjectList(page)).getByTestId("project-item").filter({ has: page.getByTestId("project").filter({ hasText: basename(root) }) })
  await unfold(project)
  await project.getByTestId("worktree").filter({ hasText: BRANCH }).getByRole("button").first().click({ button: "right" })
  await page.getByRole("menuitem", { name: "Open board", exact: true }).click()
  await expect(page.getByTestId("scope-projects")).toBeVisible({ visible: !phone })
}

test("open a linked worktree's board from the sidebar, switch repositories, and start a session in that worktree", async ({ page }, info) => {
  test.setTimeout(180_000)
  const phone = info.project.name === "phone"
  const { runtime, root } = await fixture(`board-linked-${info.project.name}`)
  /** Lists before the linked worktree's repository, which a new chat must not fall back to. */
  const other = await fixture(`board-another-${info.project.name}`)
  const linked = join(runtime.project, `board-worktrees-${info.project.name}`, BRANCH)
  await exec("git", ["worktree", "add", "-q", "-b", BRANCH, linked], { cwd: root, env: runtime.env })
  const linkedRoot = await realpath(linked)
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  await signIn(page, runtime, root)
  await projectsRequest(page, { method: "POST", body: JSON.stringify({ path: other.root }) })
  await page.reload()
  await expect(page.getByTestId("prompt")).toBeVisible()

  const openBoardFromSidebar = () => openWorktreeBoard(page, phone, root)
  const repository = page.getByRole("button", { name: /^Repository: / }).filter({ visible: true })
  const switchTo = async (name: string) => {
    await repository.click()
    await page.getByRole("menuitemradio", { name, exact: true }).click()
    await expect(repository).toHaveAccessibleName(`Repository: ${name}`)
  }
  await openBoardFromSidebar()
  await expect(repository).toHaveAccessibleName(`Repository: ${basename(root)}`)
  await switchTo(basename(other.root))
  await switchTo(basename(root))
  await openBoardFromSidebar()

  const backlog = page.getByRole("region", { name: "Backlog", exact: true }).filter({ visible: true })
  await backlog.getByRole("button", { name: "Add card to Backlog", exact: true }).click()
  await backlog.getByRole("textbox", { name: "New card in Backlog", exact: true }).fill(FIRST)
  await backlog.getByRole("textbox", { name: "New card in Backlog", exact: true }).press("Enter")
  const card = backlog.getByTestId("board-card").filter({ hasText: FIRST })
  const id = await cardId(card)
  await card.getByRole("button", { name: `Card actions for ${FIRST}`, exact: true }).click()
  await page.getByRole("menuitem", { name: "Start session", exact: true }).click()
  const form = page.getByTestId("new-session-flow").filter({ visible: true })
  await expect(form.getByTestId("place-chip")).toHaveAttribute("title", linkedRoot)
  await expect(form.getByTestId("starter-prompt")).toHaveValue(`${FIRST}\n\n${keepCurrent(id)}`)
  await form.getByTestId("new-session").click()
  await expect(page.getByTestId("chat").filter({ visible: true }).getByTestId("user-message").filter({ hasText: FIRST })).toBeVisible()
  await expect(page.getByTestId("chat").filter({ visible: true }).getByText(UNSCRIPTED_REPLY, { exact: true }).first()).toBeVisible({ timeout: REPLY_TIMEOUT })

  await expect.poll(async () => {
    const projects = await projectsRequest<ListedProject[]>(page)
    return projects.flatMap(project => project.worktrees ?? []).find(tree => tree.root === linkedRoot)?.sessions.map(session => session.cwd)
  }, { timeout: LINK_TIMEOUT }).toEqual([linkedRoot])

  await openBoardFromSidebar()
  await backlog.getByRole("button", { name: "Add card to Backlog", exact: true }).click()
  await backlog.getByRole("textbox", { name: "New card in Backlog", exact: true }).fill(SECOND)
  await backlog.getByRole("textbox", { name: "New card in Backlog", exact: true }).press("Enter")
  await backlog.getByTestId("board-card").filter({ hasText: SECOND }).getByRole("button", { name: SECOND, exact: true }).click()
  const dialog = page.getByRole("dialog", { name: "Edit card", exact: true })
  const sessions = dialog.getByRole("region", { name: "Sessions", exact: true })
  await sessions.getByRole("button", { name: "Link session…", exact: true }).click()
  const named = page.getByText(BRANCH, { exact: true })
  await page.getByRole("list", { name: "Sessions", exact: true }).getByRole("button").filter({ has: named }).click()
  await expect(sessions).toContainText("Linked")
  await dialog.getByRole("button", { name: "Cancel", exact: true }).click()
  await expect(dialog).toBeHidden()
  await openFilters(page)
  await page.getByRole("button", { name: "Filter by session", exact: true }).filter({ visible: true }).click()
  await expect(page.getByRole("menuitemcheckbox").filter({ has: named })).toHaveCount(1)
  await page.keyboard.press("Escape")
  await page.keyboard.press("Escape")
  expect(errors).toEqual([])
})

test("start a card's session in a new worktree of a linked checkout that left main behind, without its uncommitted changes", async ({ page }, info) => {
  test.setTimeout(180_000)
  const phone = info.project.name === "phone"
  const { runtime, root } = await fixture(`board-fresh-${info.project.name}`)
  const git = (cwd: string, ...args: string[]) => exec("git", args, { cwd, env: runtime.env }).then(({ stdout }) => stdout.trim())
  const linked = join(runtime.project, `board-fresh-worktrees-${info.project.name}`, BRANCH)
  await git(root, "worktree", "add", "-q", "-b", BRANCH, linked)
  const linkedRoot = await realpath(linked)
  const mainRoot = await realpath(root)
  await writeFile(join(linkedRoot, "login.ts"), "export const login = true\n")
  await git(linkedRoot, "add", ".")
  await git(linkedRoot, "commit", "-q", "-m", PINNED)
  const linkedHead = await git(linkedRoot, "rev-parse", "HEAD")
  const before = await git(root, "worktree", "list", "--porcelain")
  await writeFile(join(linkedRoot, UNCOMMITTED), "not committed\n")
  await writeFile(join(linkedRoot, "README.md"), "# Demo, edited\n")
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  await signIn(page, runtime, root)
  await openWorktreeBoard(page, phone, root)

  const backlog = page.getByRole("region", { name: "Backlog", exact: true }).filter({ visible: true })
  await backlog.getByRole("button", { name: "Add card to Backlog", exact: true }).click()
  await backlog.getByRole("textbox", { name: "New card in Backlog", exact: true }).fill(FIRST)
  await backlog.getByRole("textbox", { name: "New card in Backlog", exact: true }).press("Enter")
  const card = backlog.getByTestId("board-card").filter({ hasText: FIRST })
  const id = await cardId(card)
  const starter = page.getByTestId("new-session-flow").filter({ visible: true })
  const prompt = starter.getByTestId("starter-prompt")
  const fresh = starter.getByRole("button", { name: NEW_WORKTREE, exact: true })
  await card.getByRole("button", { name: `Card actions for ${FIRST}`, exact: true }).click()
  await page.getByRole("menuitem", { name: START_IN_NEW_WORKTREE, exact: true }).click()
  await expect(fresh).toHaveAttribute("aria-pressed", "true")
  await prompt.fill(LONG_DESCRIPTION)
  await expect(starter.getByTestId("new-session")).toBeInViewport()
  await (await tabsOf(page)).locator('[data-testid="chat-tab"]:not([data-session-id])').locator("..").getByTestId("close-tab").click()
  await closeTabList(page)
  await expect(card).toBeVisible()
  expect(await git(root, "worktree", "list", "--porcelain")).toBe(before)
  await card.getByRole("button", { name: FIRST, exact: true }).click()
  const dialog = page.getByRole("dialog", { name: "Edit card", exact: true })
  await dialog.getByRole("textbox", { name: "Description", exact: true }).fill(DESCRIPTION)
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-card.png`), animations: "disabled" })
  await dialog.getByRole("region", { name: "Sessions", exact: true }).getByRole("button", { name: START_IN_NEW_WORKTREE, exact: true }).click()
  await page.getByRole("dialog", { name: SAVE_CHANGES, exact: true }).getByRole("button", { name: "Save", exact: true }).click()
  await expect(dialog).toBeHidden()

  await expect(prompt).toHaveValue(`${FIRST}\n\n${DESCRIPTION}\n\n${keepCurrent(id)}`)
  await expect(starter.getByTestId("place-chip")).toHaveAttribute("title", linkedRoot)
  await expect(fresh).toHaveAttribute("aria-pressed", "true")
  await page.emulateMedia({ colorScheme: "dark" })
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-board-starter.png`), animations: "disabled" })
  await prompt.fill(FRESH_PROMPT)
  await fresh.click()
  await expect(fresh).toHaveAttribute("aria-pressed", "false")
  await fresh.click()
  await expect(fresh).toHaveAttribute("aria-pressed", "true")
  await expect(prompt).toHaveValue(FRESH_PROMPT)
  const start = starter.getByTestId("new-session")
  await expect(start).toHaveText(START_AND_SEND)
  await start.click()

  const chat = page.getByTestId("chat").filter({ visible: true })
  await expect(chat.getByText(UNSCRIPTED_REPLY, { exact: true }).first()).toBeVisible({ timeout: REPLY_TIMEOUT })
  await expect(chat.getByTestId("user-message")).toHaveCount(1)
  await expect(chat.getByTestId("user-message")).toContainText(FRESH_PROMPT)
  await expect(page.getByTestId("session-cards").filter({ visible: true })).toContainText(FIRST, { timeout: LINK_TIMEOUT })

  const checkouts = async () => (await projectsRequest<ListedProject[]>(page)).find(project => project.worktrees?.some(tree => tree.root === linkedRoot))?.worktrees ?? []
  const added = async () => (await checkouts()).filter(tree => tree.root !== mainRoot && tree.root !== linkedRoot)
  await expect.poll(async () => (await added()).map(tree => tree.sessions.length), { timeout: LINK_TIMEOUT }).toEqual([1])
  const { root: created, sessions } = (await added())[0]!
  expect(sessions.map(session => session.cwd)).toEqual([created])
  expect((await checkouts()).find(tree => tree.root === linkedRoot)?.sessions).toEqual([])
  expect(await git(created, "rev-parse", "HEAD")).toBe(linkedHead)
  expect(await git(created, "status", "--porcelain", "--untracked-files=all")).toBe("")
  expect([BRANCH, "main"]).not.toContain(await git(created, "symbolic-ref", "--short", "HEAD"))
  expect(await git(linkedRoot, "symbolic-ref", "--short", "HEAD")).toBe(BRANCH)
  expect(await readFile(join(linkedRoot, UNCOMMITTED), "utf8")).toBe("not committed\n")
  expect(errors).toEqual([])
})
