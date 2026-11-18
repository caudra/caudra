import { expect, test, type Locator, type Page } from "@playwright/test"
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
import { sessionAfter, startSession } from "./actions"

const exec = promisify(execFile)
const SEARCH_WORD = "woven-saffron"
const MAIN_BRANCH = "session-main"
const ONE_DELETE = /^Delete “.+”\?$/
type TestWindow = Window & { sessionSocket?: WebSocket }

async function rpc(page: Page, method: string, params: Record<string, unknown>) {
  return page.evaluate(
    ({ method, params }) =>
      new Promise((resolve, reject) => {
        const socket = (window as TestWindow).sessionSocket!
        const id = `e2e-${crypto.randomUUID()}`
        const timer = setTimeout(() => {
          socket.removeEventListener("message", hear)
          reject(new Error("ACP fixture request timed out"))
        }, 15_000)
        const hear = (event: MessageEvent) => {
          const message = JSON.parse(event.data)
          if (message.id !== id) return
          clearTimeout(timer)
          socket.removeEventListener("message", hear)
          if (message.error) reject(new Error(JSON.stringify(message.error)))
          else resolve(message.result)
        }
        socket.addEventListener("message", hear)
        socket.send(JSON.stringify({ jsonrpc: "2.0", id, method, params }))
      }),
    { method, params }
  )
}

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
  page.on("pageerror", (error) => errors.push(error.message))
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
  await page.addInitScript(() => {
    const Native = window.WebSocket
    window.WebSocket = class extends Native {
      constructor(url: string | URL, protocols?: string | string[]) {
        super(url, protocols)
        if (String(url).endsWith("/api/acp?node=self")) (window as TestWindow).sessionSocket = this
      }
    }
  })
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
    if ((await chip.getAttribute("aria-expanded")) !== "true") await chip.click()
    await flow
      .getByLabel("Project", { exact: true })
      .selectOption({ label: `sessions-${info.project.name}` })
  }
  const firstPath = new URL(page.url()).pathname
  await choosePlace()
  await flow.getByTestId("use-place").click()
  await flow.getByTestId("new-session").click()
  await sessionAfter(page, firstPath)
  const second = routed()
  input = chatOf(second).getByTestId("prompt")
  await input.fill(IMAGE_PROMPT)
  await input.press("Enter")
  await expect(chatOf(second).getByText(IMAGE_REPLY, { exact: true })).toBeVisible()
  await expect(chatOf(second)).toHaveAttribute("data-busy", "false")
  await rpc(page, "session/close", { sessionId: first })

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
    await page.getByTestId("scope").filter({ visible: true }).click()
    await expect(page.getByTestId("scope-projects")).toBeVisible()
    await page.screenshot({
      path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-sessions-scope.png`),
      animations: "disabled",
    })
    await page
      .getByTestId("project")
      .filter({ hasText: `sessions-${info.project.name}` })
      .click()
    await expect(page.getByTestId("scope-projects")).not.toBeVisible()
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
  await expect(row(first).getByTestId("session-snippet")).toHaveText(IMAGE_PROMPT)
  await expect(page.locator('[data-section="working"]')).toHaveCount(0)
  const card = page.getByTestId("rail-card")
  if (!phone) {
    await row(first).hover()
    await expect(card.getByTestId("card-first-prompt")).toContainText(SMOKE_PROMPT)
    await expect(card.getByTestId("card-last-prompt")).toContainText(IMAGE_PROMPT)
    await row(second).hover()
    await expect(card.getByTestId("card-first-prompt")).toContainText(IMAGE_PROMPT)
    await expect(card.getByTestId("card-last-prompt")).toHaveCount(0)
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
  const list = page.locator('[data-sidebar="content"]').filter({ visible: true })
  const heading = page.locator('[data-section="pinned"] summary')
  const box = async (locator: Locator) => (await locator.boundingBox())!
  await list.evaluate((element) => {
    element.style.flex = "none"
    element.style.height = "140px"
    element.scrollTop = 20
  })
  expect((await box(heading)).y).toBeCloseTo((await box(list)).y, 0)
  await list.evaluate((element) => (element.scrollTop = element.scrollHeight))
  await pins.first().focus()
  const stuck = await box(heading)
  expect((await box(pins.first())).y).toBeGreaterThanOrEqual(stuck.y + stuck.height - 0.5)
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
  await row(first).click()
  input = chatOf(first).getByTestId("prompt")
  await input.fill(HOLD_PROMPT)
  await input.press("Enter")
  await expect(chatOf(first).getByText(HOLD_STATUS, { exact: true })).toBeVisible()
  await sidebar()
  await row(second).click()
  await sidebar()
  await expect(row(first).getByTestId("attention-pill")).toHaveAttribute(
    "data-attention",
    "working"
  )
  await page.screenshot({
    path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-sessions-sidebar.png`),
    animations: "disabled",
  })
  await page.request.post(`${runtime.modelOrigin}/release`)
  await expect(row(first).getByTestId("attention-pill")).toHaveAttribute("data-attention", "unseen")
  await row(first).click()
  await expect(chatOf(first).getByText("The held turn has finished.", { exact: true })).toBeVisible()
  await sidebar()
  await expect(row(first).locator('[data-attention="unseen"]')).toHaveCount(0)
  await hideSidebar()

  const beforeWorktree = new URL(page.url()).pathname
  await choosePlace()
  await flow
    .getByLabel("Worktree", { exact: true })
    .selectOption({ label: "Create a new worktree" })
  await flow.getByLabel("New branch", { exact: true }).fill(`session-flow-${info.project.name}`)
  await flow.getByLabel("Base branch", { exact: true }).selectOption(MAIN_BRANCH)
  await page.screenshot({
    path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-sessions-new.png`),
    animations: "disabled",
  })
  await flow.getByTestId("use-place").click()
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
    await page.getByTestId("scope").filter({ visible: true }).click()
    await target.click()
    await expect(page.getByTestId("scope-projects")).not.toBeVisible()
  }
  await pickRow(projectRow)
  await expect(row(inWorktree).getByTestId("session-place")).toContainText(branch)
  await expect(row(first)).toBeVisible()
  await pickRow(worktreeRow)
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
  await expect(page.getByTestId("sessions").getByTestId("session-row").first()).toBeVisible()
  const deleted = phone ? [fork, inWorktree] : [fork, inWorktree, first, second]
  for (const id of deleted) await expect(row(id)).toHaveCount(0)
  expect(errors).toEqual([])
})
