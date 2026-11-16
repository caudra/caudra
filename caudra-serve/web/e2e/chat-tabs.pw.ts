import { expect, test, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { IMAGE_PROMPT, IMAGE_REPLY, SMOKE_PROMPT, SMOKE_REPLY } from "./model"
import { RENAME_SESSION, SESSION_MENU } from "../src/lib/menu-labels"

const exec = promisify(execFile)
const DRAG_STEPS = 8
const EDGE_INSET = 12
const MIDDLE = "middle"
const RENAMED = "Stop the second artifact upload"

async function signIn(page: Page, cwd: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startHere(page, cwd)
}

/** Starts a session in `cwd` from the new chat the page shows. */
async function startHere(page: Page, cwd: string) {
  const flow = page.getByTestId("new-session-flow").filter({ visible: true })
  await expect(flow).toBeVisible()
  if (!(await flow.getByTestId("cwd").isVisible())) await flow.getByText("Advanced directory", { exact: true }).click()
  await flow.getByTestId("cwd").fill(cwd)
  await flow.getByTestId("new-session").click()
  await expect(shownChat(page).getByTestId("prompt")).toBeVisible()
}

const shownChat = (page: Page) => page.getByTestId("chat").filter({ visible: true })
const chatOf = (page: Page, session: string) => page.locator(`[data-testid="chat"][data-session-id="${session}"]`)
const tabOf = (page: Page, session: string) => page.locator(`[data-testid="chat-tab"][data-session-id="${session}"]`)
const routed = (page: Page) => new URL(page.url()).pathname.split("/").at(-1)!

async function prompt(chat: Locator, text: string) {
  await chat.getByTestId("prompt").fill(text)
  await chat.getByTestId("prompt").press("Enter")
}

async function projectRoot(name: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, name)
  await mkdir(root, { recursive: true })
  return root
}

async function newChat(page: Page) {
  await page.getByRole("button", { name: "New tab", exact: true }).filter({ visible: true }).first().click()
  await page.getByTestId("new-chat").click()
}

test("chats open as tabs side by side, stream at once, and outlive their tabs and a reload", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "panes side by side need a wide screen and a fine pointer")
  test.setTimeout(120_000)
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const root = await projectRoot(`chat-tabs-${info.project.name}`)
  await signIn(page, root)
  const first = routed(page)
  await expect(page.getByTestId("chat-tab")).toHaveCount(1)

  await newChat(page)
  await expect(page.getByTestId("chat-tab")).toHaveCount(2)
  await startHere(page, root)
  await expect.poll(() => routed(page)).not.toBe(first)
  const second = routed(page)
  await expect(tabOf(page, first)).toHaveCount(1)
  await expect(tabOf(page, second)).toHaveAttribute("aria-selected", "true")

  await page.getByRole("button", { name: "Tab actions", exact: true }).click()
  await page.getByRole("menuitem", { name: "Split right", exact: true }).click()
  const panes = page.getByTestId("center-pane")
  await expect(panes).toHaveCount(2)
  await expect(chatOf(page, first)).toBeVisible()
  await expect(chatOf(page, second)).toBeVisible()

  await prompt(chatOf(page, first), SMOKE_PROMPT)
  await prompt(chatOf(page, second), IMAGE_PROMPT)
  await expect(chatOf(page, first).getByText(SMOKE_REPLY, { exact: true })).toBeVisible()
  await expect(chatOf(page, second).getByText(IMAGE_REPLY, { exact: true })).toBeVisible()
  await expect(chatOf(page, first).getByText(IMAGE_REPLY, { exact: true })).toHaveCount(0)
  await chatOf(page, first).getByTestId("prompt").click()
  await expect.poll(() => routed(page)).toBe(first)
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, "chat-tabs-side-by-side.png"), animations: "disabled" })

  await tabOf(page, second).locator("..").getByTestId("close-tab").click()
  await expect(tabOf(page, second)).toHaveCount(0)
  await expect(panes).toHaveCount(1)
  const row = (session: string) => page.locator(`[data-testid="session-row"][data-session-id="${session}"]`)
  await expect(row(second)).toBeVisible()

  await row(second).click({ button: MIDDLE })
  await expect(tabOf(page, second)).toHaveAttribute("aria-selected", "true")
  await expect(chatOf(page, second).getByText(IMAGE_REPLY, { exact: true })).toBeVisible()
  await expect(page.getByTestId("chat-tab")).toHaveCount(2)

  await tabOf(page, second).locator("..").getByTestId("close-tab").click()
  await row(second).click()
  await expect(page.getByTestId("chat-tab")).toHaveCount(1)
  await expect(tabOf(page, second)).toHaveAttribute("aria-selected", "true")
  await expect.poll(() => routed(page)).toBe(second)

  await page.goBack()
  await expect.poll(() => routed(page)).toBe(first)
  await expect(tabOf(page, first)).toHaveAttribute("aria-selected", "true")
  await expect(page.getByTestId("chat-tab")).toHaveCount(1)

  const box = (await panes.boundingBox())!
  await row(second).hover()
  await page.mouse.down()
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2, { steps: DRAG_STEPS })
  await expect(page.getByTestId("pane-drop-target")).toBeVisible()
  await page.mouse.move(box.x + box.width - EDGE_INSET, box.y + box.height / 2, { steps: DRAG_STEPS })
  await page.mouse.up()
  await expect(panes).toHaveCount(2)
  await expect(page.getByRole("region", { name: "Pane 2", exact: true }).getByTestId("chat-tab")).toHaveAttribute("data-session-id", second)

  await page.reload()
  await expect(panes).toHaveCount(2)
  await expect(chatOf(page, first).getByText(SMOKE_REPLY, { exact: true })).toBeVisible()
  await expect(chatOf(page, second).getByText(IMAGE_REPLY, { exact: true })).toBeVisible()
  expect(errors).toEqual([])
})

test("a phone switches between chat tabs, and closing one leaves its session listed", async ({ page }, info) => {
  test.skip(info.project.name !== "phone", "the phone layout shows every pane's tabs in one")
  test.setTimeout(120_000)
  const root = await projectRoot(`chat-tabs-${info.project.name}`)
  await signIn(page, root)
  const first = routed(page)

  await newChat(page)
  await startHere(page, root)
  await expect.poll(() => routed(page)).not.toBe(first)
  const second = routed(page)
  await prompt(shownChat(page), SMOKE_PROMPT)
  await expect(chatOf(page, second).getByText(SMOKE_REPLY, { exact: true })).toBeVisible()

  await tabOf(page, first).click()
  await expect.poll(() => routed(page)).toBe(first)
  await expect(shownChat(page)).toHaveAttribute("data-session-id", first)

  await tabOf(page, second).click()
  await tabOf(page, second).locator("..").getByTestId("close-tab").click()
  await expect(page.getByTestId("chat-tab")).toHaveCount(1)
  await expect.poll(() => routed(page)).toBe(first)
  await page.getByRole("button", { name: "Toggle Sidebar", exact: true }).click()
  await expect(page.locator(`[data-testid="session-row"][data-session-id="${second}"]`)).toBeVisible()
})

test("a chat tab's tooltip names its directory, and the tab's and the strip's menus rename its session", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "a tab's context menu needs a mouse")
  const root = await projectRoot(`chat-tab-rename-${info.project.name}`)
  await signIn(page, root)
  const tab = tabOf(page, routed(page))
  await expect.poll(async () => (await tab.getAttribute("title"))?.split("\n").at(-1)).toBe(root)

  await tab.click({ button: "right" })
  await page.getByRole("menuitem", { name: RENAME_SESSION, exact: true }).click()
  const title = page.getByRole("textbox", { name: "Session title", exact: true })
  await title.fill(RENAMED)
  await title.press("Enter")
  await expect(tab).toContainText(RENAMED)
  await expect(title).toHaveCount(0)
  await expect(tab).toBeFocused()

  const sessionMenu = shownChat(page).getByRole("button", { name: SESSION_MENU, exact: true })
  await sessionMenu.click()
  await page.getByRole("menuitem", { name: RENAME_SESSION, exact: true }).click()
  await expect(title).toHaveValue(RENAMED)
  await page.keyboard.press("Escape")
  await expect(title).toHaveCount(0)
  await expect(sessionMenu).toBeFocused()
})
