import { expect, test, type Locator } from "./test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import type { RevertAnchor } from "../client/src/acp/controls"
import { appAction } from "./menus"
import {
  HOLD_PROMPT,
  HOLD_STATUS,
  IMAGE_PROMPT,
  IMAGE_REPLY,
  SMOKE_PROMPT,
  SMOKE_REPLY,
} from "./model"
import { expectSessionList, openPlacePicker, sessionAfter, showProjectList, startSession } from "./actions"
import { captureSessionSocket, closeSession } from "./session-socket"

const exec = promisify(execFile)
const SEARCH_WORD = "woven-saffron"
const MAIN_BRANCH = "session-main"
const ONE_DELETE = /^Delete “.+”\?$/
/** Less than the sidebar holds, so that it scrolls. */
const SHORT_LIST_PX = 220
/** How far behind the search box the pinned sessions start once the sidebar scrolled. */
const BEHIND_SEARCH_PX = 20
/** The sidebar's empty list, as `NO_SESSIONS` in src/sessions/session-list.tsx, which Node cannot load. */
const NO_SESSIONS = "No sessions yet."

test("manage conversations, search messages, fork and finish a background turn", async ({
  page,
}, info) => {
  test.setTimeout(240_000)
  page.setDefaultTimeout(15_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, `sessions-${info.project.name}`)
  await mkdir(root)
  await writeFile(join(root, "fixture.txt"), "Hello from the sessions fixture.\n")
  const git = (...args: string[]) => exec("git", args, { cwd: root, env: runtime.env })
  await git("init", "-b", MAIN_BRANCH)
  await git("config", "user.name", "Session test")
  await git("config", "user.email", "session@example.invalid")
  await git("config", "commit.gpgsign", "false")
  await git("add", ".")
  await git("commit", "-m", "test: session fixture")
  const errors: string[] = []
  const forks: { sessionId: string; messageId?: string; at?: RevertAnchor }[] = []
  page.on("console", (message) => {
    if (message.type() === "error" && message.text().includes("Content Security Policy"))
      errors.push(message.text())
  })
  page.on("websocket", (socket) =>
    socket.on("framesent", ({ payload }) => {
      const message = JSON.parse(payload.toString())
      if (message.method === "_caudra/session/fork") forks.push(message.params)
    })
  )
  await captureSessionSocket(page)
  const { stdout } = await exec(runtime.binary, ["serve"], {
    env: runtime.env,
    cwd: runtime.project,
  })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, root)
  const routed = () => new URL(page.url()).pathname.split("/").at(-1)!
  const chatOf = (id: string) => page.locator(`[data-testid="chat"][data-session-id="${id}"]`)
  await expect(page.getByTestId("prompt")).toBeVisible()
  const first = routed()
  let input = chatOf(first).getByTestId("prompt")
  await input.fill(`${SMOKE_PROMPT} ${SEARCH_WORD} ${info.project.name}`)
  await input.press("Enter")
  await expect(chatOf(first).getByText(SMOKE_REPLY, { exact: true })).toBeVisible()
  await expect(chatOf(first)).toHaveAttribute("data-busy", "false")
  await input.fill(IMAGE_PROMPT)
  await input.press("Enter")
  await expect(chatOf(first).getByText(IMAGE_REPLY, { exact: true })).toBeVisible()
  await expect(chatOf(first)).toHaveAttribute("data-busy", "false")

  const flow = page.getByTestId("new-session-flow").filter({ visible: true })
  const choosePlace = async () => {
    await appAction(page, "New session")
    const chip = flow.getByTestId("place-chip")
    await expect(chip).toBeVisible()
    const picker = await openPlacePicker(chip)
    await picker.getByRole("searchbox", { name: "Search places" }).fill(`sessions-${info.project.name}`)
    await picker.locator(`[data-cwd="${root}"]`).click()
  }
  const firstPath = new URL(page.url()).pathname
  const originalEffort = await chatOf(first).getByTestId("picker-effort").textContent()
  await choosePlace()
  const effort = flow.getByRole("combobox", { name: "Effort" })
  const resolved = (await effort.textContent())!.replace("Effort: ", "")
  expect(resolved).not.toBe("Default")
  await effort.click()
  await expect(page.getByRole("option", { name: `Default · ${resolved}`, exact: true })).toBeVisible()
  const levels = await page.getByRole("option").allTextContents()
  const selected = levels.find(level => !level.startsWith("Default") && level !== originalEffort)!
  await page.getByRole("option", { name: selected, exact: true }).click()
  await expect(effort).toHaveText(`Effort: ${selected}`)
  await flow.getByTestId("starter-prompt").fill(IMAGE_PROMPT)
  await flow.getByTestId("new-session").click()
  await sessionAfter(page, firstPath)
  const second = routed()
  await expect(chatOf(second).getByTestId("picker-effort")).toHaveText(selected)
  await expect(chatOf(second).getByText(IMAGE_REPLY, { exact: true })).toBeVisible()
  await expect(chatOf(second)).toHaveAttribute("data-busy", "false")
  await closeSession(page, first)

  const phone = info.project.name === "phone"
  const sidebar = async () => {
    if (!phone) return
    const sheet = page.getByRole("dialog", { name: "Sidebar", exact: true })
    if ((await sheet.evaluateAll((sheets) => sheets[0]?.getAttribute("data-state"))) === "open")
      return
    await expect(sheet).not.toBeVisible()
    await page.getByRole("button", { name: "Toggle Sidebar", exact: true }).click()
    await expect(sheet).toHaveAttribute("data-state", "open")
  }
  const hideSidebar = async () => {
    if (phone) {
      await page.keyboard.press("Escape")
      await expect(page.getByRole("dialog", { name: "Sidebar", exact: true })).not.toBeVisible()
    }
  }
  const pickProject = async () => {
    await showProjectList(page)
    await page.screenshot({
      path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-sessions-scope.png`),
      animations: "disabled",
    })
    await page
      .getByTestId("project")
      .filter({ hasText: `sessions-${info.project.name}` })
      .click()
    await expectSessionList(page)
    await expect(page.getByTestId("scope-label")).toContainText(`sessions-${info.project.name}`)
  }
  const row = (id: string) => page.locator(`[data-testid="session-row"][data-session-id="${id}"]`)
  const action = async (id: string, label: string) => {
    await row(id)
      .locator("..")
      .getByRole("button", { name: /^Actions for / })
      .click()
    await page.getByRole("menuitem", { name: label, exact: true }).click()
  }
  await sidebar()
  await pickProject()
  await expect(row(first)).toBeVisible()
  // The click that picked the project may have left the pointer on the row, which then hides its age.
  await page.mouse.move(0, 0)
  await expect(row(first).getByTestId("session-age")).toBeVisible()
  await expect(page.locator('[data-section="working"]')).toHaveCount(0)
  await expect(page.locator('[data-section="done"]')).toHaveCount(0)
  await row(second).click()
  await sidebar()
  const recent = page.locator('[data-section="recent"]')
  const recentHeading = recent.locator(":scope > summary")
  await recentHeading.click()
  await expect(recent.locator(row(second))).not.toBeVisible()
  await expect(row(second).filter({ visible: true })).toHaveCount(1)
  await recentHeading.click()
  await expect(recent.locator(row(second))).toBeVisible()
  const card = page.getByTestId("rail-card")
  if (!phone) {
    await row(first).hover()
    await expect(card.getByTestId("card-first-prompt")).toContainText(SMOKE_PROMPT)
    await expect(card.getByTestId("card-last-prompt")).toContainText(IMAGE_PROMPT)
    const away = (await chatOf(second).boundingBox())!
    await page.mouse.move(away.x + away.width / 2, away.y + away.height / 2)
    await expect(card).not.toBeVisible()
    await row(second).hover()
    await expect(card.getByTestId("card-last-prompt")).toContainText(IMAGE_PROMPT)
    await expect(card.getByTestId("card-first-prompt")).toHaveCount(0)
    await row(second).click()
    await expect(card).not.toBeVisible()
    await row(first).hover()
    await expect(card.getByTestId("card-first-prompt")).toContainText(SMOKE_PROMPT)
  }
  await action(first, "Rename")
  await expect(card).not.toBeVisible()
  const title = `Research ${info.project.name}`
  await page.getByRole("textbox", { name: "Session title", exact: true }).fill(title)
  await page.getByRole("button", { name: "Save", exact: true }).click()
  await expect(row(first)).toContainText(title)
  await action(first, "Pin")
  await action(second, "Pin")
  const pins = page.locator('[data-section="pinned"] [data-testid="session-row"]')
  await expect(pins).toHaveCount(2)
  await action(second, "Move pin up")
  await expect(pins.first()).toHaveAttribute("data-session-id", second)
  await row(second).focus()
  await page.keyboard.press("Alt+Shift+ArrowDown")
  await expect(pins.first()).toHaveAttribute("data-session-id", first)
  if (!phone) {
    await row(second).locator("../..").dragTo(row(first).locator("../.."))
    await expect(pins.first()).toHaveAttribute("data-session-id", second)
  }
  await action(first, "Archive")
  await expect(row(first)).toHaveCount(0)
  await page
    .locator("[data-sonner-toast]")
    .filter({ hasText: "Session archived" })
    .getByRole("button", { name: "Undo", exact: true })
    .click()
  if (phone)
    await expect(page.getByRole("dialog", { name: "Sidebar", exact: true })).not.toBeVisible()
  await sidebar()
  await expect(row(first)).toBeVisible()
  await action(first, "Archive")
  await expect(row(first)).toHaveCount(0)
  await expect(page.locator("[data-sonner-toast]").filter({ hasText: "Session archived" })).toHaveCount(0)
  await page.getByText("Archived", { exact: true }).click()
  await expect(row(first)).toBeVisible()
  await action(first, "Unarchive")
  await expect(pins.filter({ hasText: title })).toBeVisible()
  const list = page.getByTestId("sidebar-scroller").filter({ visible: true })
  const pinned = page.locator('[data-section="pinned"]')
  const heading = pinned.locator("summary")
  const box = async (locator: Locator) => (await locator.boundingBox())!
  const bottomOf = (area: { y: number; height: number }) => area.y + area.height
  await list.evaluate((element, height) => {
    element.style.flex = "none"
    element.style.height = `${height}px`
  }, SHORT_LIST_PX)
  const search = list.getByTestId("session-search")
  const scrollBy = (distance: number) => list.evaluate((element, by) => element.scrollBy(0, by), distance)
  await scrollBy((await box(search)).y - (await box(list)).y)
  await scrollBy((await box(pinned)).y - bottomOf(await box(search)) + BEHIND_SEARCH_PX)
  await expect.poll(async () => (await box(pinned)).y).toBeLessThan(bottomOf(await box(search)))
  expect((await box(heading)).y).toBeGreaterThanOrEqual(bottomOf(await box(search)))
  await list.evaluate((element) => (element.scrollTop = element.scrollHeight))
  await pins.first().focus()
  expect((await box(pins.first())).y).toBeGreaterThanOrEqual(bottomOf(await box(heading)) - 0.5)
  await list.evaluate((element) => {
    element.style.flex = ""
    element.style.height = ""
  })
  if (!phone) {
    await row(first).focus()
    await page.keyboard.press("F2")
    await expect(page.getByRole("textbox", { name: "Session title", exact: true })).toBeFocused()
    await page.keyboard.press("Escape")
    await expect(row(first)).toBeFocused()
    await page.keyboard.press("Home")
    await expect(page.getByTestId("sessions").getByTestId("session-row").first()).toBeFocused()
    await row(first).click({ modifiers: ["ControlOrMeta"] })
    await row(second).click({ modifiers: ["ControlOrMeta"] })
    await expect(page.getByTestId("selection")).toContainText("2 selected")
    await page.getByTestId("archive-selected").click()
    const listed = page.locator('[data-testid="sessions"] [data-testid="session-row"]')
    await expect(listed).toHaveCount(0)
    await page
      .locator("[data-sonner-toast]")
      .filter({ hasText: "2 sessions archived" })
      .getByRole("button", { name: "Undo", exact: true })
      .click()
    await expect(listed).toHaveCount(2)
  }
  await hideSidebar()

  await appAction(page, "Search everything")
  const palette = page.getByRole("dialog", { name: "Go to anything", exact: true })
  await palette.getByRole("combobox").fill(SEARCH_WORD)
  const match = palette
    .getByRole("group", { name: "In messages", exact: true })
    .getByRole("option")
    .filter({ hasText: title })
  await expect(match).toBeVisible()
  await page.screenshot({
    path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-sessions-palette.png`),
    animations: "disabled",
  })
  await match.click()
  await expect(page).toHaveURL(new RegExp(`/sessions/${first}`))
  await page.reload()
  await expect(chatOf(first).getByTestId("prompt")).toBeEnabled()
  await chatOf(first).getByTestId("user-message").filter({ hasText: IMAGE_PROMPT }).getByTestId("row-details").click()
  await page.getByRole("menuitem", { name: "Fork before this prompt", exact: true }).click()
  await expect.poll(routed).not.toBe(first)
  const fork = routed()
  await expect(chatOf(fork).getByText(SMOKE_REPLY, { exact: true })).toBeVisible()
  await expect(chatOf(fork).getByText(IMAGE_REPLY, { exact: true })).not.toBeVisible()
  expect(forks).toHaveLength(1)
  expect(forks[0]?.sessionId).toBe(first)
  expect(forks[0]?.at).toMatchObject({ role: "user", messageId: expect.any(String) })
  expect(forks[0]).not.toHaveProperty("messageId")
  await sidebar()
  await expect(page.getByTestId("scope-label").filter({ visible: true })).toContainText(
    `sessions-${info.project.name}`
  )
  await pickProject()
  await action(first, "Unpin")
  await row(first).click()
  input = chatOf(first).getByTestId("prompt")
  await input.fill(HOLD_PROMPT)
  await input.press("Enter")
  await expect(chatOf(first).getByText(HOLD_STATUS, { exact: true })).toBeVisible()
  await sidebar()
  await row(second).click()
  await sidebar()
  await expect(page.locator('[data-section="working"]').locator(row(first))).toHaveAttribute(
    "data-attention",
    "working"
  )
  await page.screenshot({
    path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-sessions-sidebar.png`),
    animations: "disabled",
  })
  await page.request.post(`${runtime.modelOrigin}/release`)
  const done = page.locator('[data-section="done"]')
  await expect(done.locator(row(first))).toHaveAttribute("data-attention", "unseen")
  await done.getByTestId("mark-all-read").click()
  await expect(done).toHaveCount(0)
  await expect(row(first)).not.toHaveAttribute("data-attention", "unseen")
  await row(first).click()
  await expect(chatOf(first).getByText("The held turn has finished.", { exact: true })).toBeVisible()
  await sidebar()
  await hideSidebar()

  const beforeWorktree = new URL(page.url()).pathname
  await choosePlace()
  await flow.getByRole("button", { name: "New worktree", exact: true }).click()
  await flow.getByTestId("worktree-name").fill(`session-flow-${info.project.name}`)
  await flow.getByRole("button", { name: /Worktree settings/ }).click()
  const settings = page.getByRole("dialog", { name: "New worktree" })
  await settings.getByLabel("Start from", { exact: true }).selectOption({ label: MAIN_BRANCH })
  await settings.getByRole("button", { name: "Done" }).click()
  await page.screenshot({
    path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-sessions-new.png`),
    animations: "disabled",
  })
  await expect(flow.getByTestId("place-chip")).toHaveAttribute("aria-expanded", "false")
  await flow.getByTestId("new-session").click()
  await sessionAfter(page, beforeWorktree)
  const tab = page.locator(`[data-testid="chat-tab"][data-session-id="${routed()}"]`).first()
  const cwdOf = async () => (await tab.getAttribute("title"))?.split("\n").at(-1) ?? ""
  await expect.poll(cwdOf).toMatch(/^\//)
  expect(await cwdOf()).not.toBe(root)
  const inWorktree = routed()
  input = chatOf(inWorktree).getByTestId("prompt")
  await input.fill(IMAGE_PROMPT)
  await input.press("Enter")
  await expect(chatOf(inWorktree).getByText(IMAGE_REPLY, { exact: true })).toBeVisible()
  const branch = `session-flow-${info.project.name}`
  const projectRow = page.getByTestId("project").filter({ hasText: `sessions-${info.project.name}` })
  const worktreeRow = page.getByTestId("project-item").filter({ has: projectRow }).getByTestId("worktree").filter({ hasText: branch }).locator("button").first()
  const pickRow = async (target: Locator) => {
    await sidebar()
    await showProjectList(page)
    await target.click()
  }
  await pickRow(projectRow)
  await expectSessionList(page)
  await expect(row(inWorktree).getByTestId("session-place")).toContainText(branch)
  await expect(row(first)).toBeVisible()
  await pickRow(worktreeRow)
  await expectSessionList(page)
  await expect(row(inWorktree)).toBeVisible()
  await expect(row(first)).toHaveCount(0)

  const chatTab = (id: string) => page.locator(`[data-testid="chat-tab"][data-session-id="${id}"]`)
  const toast = (text: string) => page.locator("[data-sonner-toast]").filter({ hasText: text })
  const confirmDelete = async (title: string | RegExp) => {
    const dialog = page.getByTestId("delete-sessions-dialog")
    await expect(dialog.getByRole("heading")).toHaveText(title)
    await dialog.getByTestId("confirm-delete-session").click()
    await expect(dialog).toHaveCount(0)
  }
  await pickRow(projectRow)
  await expect(page).toHaveURL(new RegExp(`/sessions/${inWorktree}`))
  if (phone) await expect(page.getByRole("dialog", { name: "Sidebar", exact: true })).not.toBeVisible()
  await sidebar()
  await expectSessionList(page)
  await expect(row(fork)).toBeVisible()
  const watcher = phone ? null : await page.context().newPage()
  const watched = watcher?.locator(`[data-testid="session-row"][data-session-id="${fork}"]`)
  if (watched) {
    await watcher!.goto("/")
    await expect(watched).toBeVisible()
  }
  await sidebar()
  await action(fork, "Delete…")
  await confirmDelete(ONE_DELETE)
  await expect(toast("1 session deleted")).toBeVisible()
  await expect(row(fork)).toHaveCount(0)
  await expect(chatTab(fork)).toHaveCount(0)
  if (watched) {
    await expect(watched).toHaveCount(0)
    await watcher!.close()
  }

  await row(inWorktree).click()
  input = chatOf(inWorktree).getByTestId("prompt")
  await input.fill(HOLD_PROMPT)
  await input.press("Enter")
  await expect(chatOf(inWorktree).getByText(HOLD_STATUS, { exact: true })).toBeVisible()
  await sidebar()
  await action(inWorktree, "Delete…")
  await confirmDelete(ONE_DELETE)
  await expect(row(inWorktree)).toHaveCount(0)
  await expect(chatTab(inWorktree)).toHaveCount(0)
  await page.request.post(`${runtime.modelOrigin}/release`)

  if (!phone) {
    await row(first).click({ modifiers: ["ControlOrMeta"] })
    await row(second).click({ modifiers: ["ControlOrMeta"] })
    await action(second, "Delete 2 sessions…")
    await page.getByRole("button", { name: "Cancel", exact: true }).click()
    await page.getByTestId("delete-selected").click()
    await confirmDelete("Delete 2 sessions?")
    await expect(toast("2 sessions deleted")).toBeVisible()
    await expect(row(first)).toHaveCount(0)
    await expect(row(second)).toHaveCount(0)
  }
  await page.reload()
  await sidebar()
  if (phone) await expect(row(first)).toBeVisible()
  else await expect(page.getByText(NO_SESSIONS, { exact: true }).filter({ visible: true })).toBeVisible()
  const deleted = phone ? [fork, inWorktree] : [fork, inWorktree, first, second]
  for (const id of deleted) await expect(row(id)).toHaveCount(0)
  expect(errors).toEqual([])
})
