import { test, expect, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

import { CREATED_BY_AGENT, DESKTOP_LABEL } from "../client/src/computers/text"
import { startSession } from "./actions"
import {
  COMPUTER_GREETING, COMPUTER_PROMPT, COMPUTER_SLOT, COMPUTER_TYPED, DESKTOP_CLICK, DESKTOP_CLICK_PROMPT, DESKTOP_CLICK_REPLY, DESKTOP_PROMPT,
  DESKTOP_REPLY, SLOTS_PATH,
} from "./model"
import { chooseTab, expectTabCount } from "./tabs"

const COMPUTERS_PAGE = "/hub/computers"
const PREDICT_KEY = "caudra-terminal-predict"
const NEVER_PREDICT = "never"
const TYPED = "hello from the computer"
const DEVICE_TOKEN = "caudra-device-token"
const CREATE_ASK = "computer.create("
const TERMINAL_ASK = "computer.terminal("
const SESSION_SETTINGS = "Session settings"
const PERMISSIONS_PICKER = "picker-permissions"
const ASK_MODE = "Ask"
const DESKTOP_TAB = "Desktop"
const AGENT_CLICKED = `Agent: click at ${DESKTOP_CLICK.x}, ${DESKTOP_CLICK.y}`
/** The refusal of the agent's input while the user holds the desktop: `DesktopError::UserHolds`. */
const USER_CONTROLS = "the user controls the desktop, so no input was sent"
/** Where Cargo puts a release build, whose server never runs the in-memory computers this spec needs. */
const RELEASE_BUILD = /[\\/]release[\\/]/

interface Runtime {
  binary: string
  env: Record<string, string>
  project: string
  modelOrigin: string
}

const runtimeOf = async (): Promise<Runtime> => JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))

async function signIn(page: Page, runtime: Runtime) {
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
}

/** Removes computer `name`, stopping it first, so a failed run leaves nothing for the next project. */
async function removeComputer(page: Page, name: string) {
  await page.evaluate(async ([key, path]) => {
    await fetch(path, { method: "DELETE", headers: { Authorization: `Bearer ${localStorage.getItem(key)}` } })
  }, [DEVICE_TOKEN, `/api/n/self/computers/${name}?stop=true`] as const)
}

/** One server serves every project, so the kernel the first project downloads stays installed for the next, and each
 * project names its own computer. The server runs the in-memory computers `CAUDRA_COMPUTERS_FAKE` turns on, which
 * only a debug build has. */
test("a person downloads the kernel, creates a computer, types in its terminal, then stops and removes it", async ({ page }, testInfo) => {
  const runtime = await runtimeOf()
  test.skip(RELEASE_BUILD.test(runtime.binary), "a release build runs no in-memory computers")
  const name = `e2e-box-${testInfo.project.name}`
  const terminalTab = `[data-testid="terminal-tab"][data-computer="${name}"]`
  await page.addInitScript(([key, value]) => localStorage.setItem(key, value), [PREDICT_KEY, NEVER_PREDICT])
  await signIn(page, runtime)
  await startSession(page, runtime.project)
  try {
    await page.goto(COMPUTERS_PAGE)
    await createAndUse(page, name, terminalTab)
  } finally {
    await removeComputer(page, name)
  }
})

test("an agent creates a computer, types in its terminal, and shows the terminal in front of the chat", async ({ page, request }, testInfo) => {
  const runtime = await runtimeOf()
  test.skip(RELEASE_BUILD.test(runtime.binary), "a release build runs no in-memory computers")
  const name = `e2e-agent-box-${testInfo.project.name}`
  const tabSelector = `[data-testid="terminal-tab"][data-computer="${name}"]`
  const terminalTab = page.locator(tabSelector).filter({ visible: true })
  const shown = terminalTab.and(page.locator('[aria-selected="true"]'))
  const card = page.getByTestId("permission-card")
  await page.addInitScript(([key, value]) => localStorage.setItem(key, value), [PREDICT_KEY, NEVER_PREDICT])
  await signIn(page, runtime)
  await expect(page.getByTestId("new-session-flow").filter({ visible: true })).toBeVisible()
  try {
    await page.goto(COMPUTERS_PAGE)
    await installKernel(page)
    await page.goto("/")
    await startSession(page, runtime.project)
    await askBeforeCalls(page)
    await request.post(`${runtime.modelOrigin}${SLOTS_PATH}`, { data: { [COMPUTER_SLOT]: name } })
    await page.getByTestId("prompt").fill(COMPUTER_PROMPT)
    await page.getByTestId("send").click()
    for (const asked of [CREATE_ASK, TERMINAL_ASK, COMPUTER_TYPED]) await allowOnce(card.filter({ hasText: asked }))
    await expect(shown).toBeVisible()
    await expect(card).toHaveCount(0)
    await expect(page.locator(".xterm-rows").filter({ visible: true })).toContainText(COMPUTER_GREETING)
    await page.getByTestId("terminal-screen").filter({ visible: true }).click()
    await page.keyboard.type("exit")
    await page.keyboard.press("Enter")
    await expect(terminalTab).toHaveAttribute("data-exited", "true")
    await page.getByTestId("close-terminal").filter({ visible: true }).click()
    await expectTabCount(page, (scope) => scope.locator(tabSelector), 0)

    await page.goto(COMPUTERS_PAGE)
    const row = page.locator(`[data-testid="computer-row"][data-computer="${name}"]`)
    await expect(row.getByTestId("computer-meta")).toContainText(CREATED_BY_AGENT)
  } finally {
    await request.post(`${runtime.modelOrigin}${SLOTS_PATH}`, { data: { [COMPUTER_SLOT]: null } })
    await removeComputer(page, name)
  }
})

test("a person watches the agent's desktop, takes it over so the agent's click is refused, then hands it back", async ({ page, context, request }, testInfo) => {
  const runtime = await runtimeOf()
  test.skip(RELEASE_BUILD.test(runtime.binary), "a release build runs no in-memory computers")
  const name = `e2e-desktop-${testInfo.project.name}`
  const slots = `${runtime.modelOrigin}${SLOTS_PATH}`
  await signIn(page, runtime)
  await expect(page.getByTestId("new-session-flow").filter({ visible: true })).toBeVisible()
  const watcher = await context.newPage()
  try {
    await page.goto(COMPUTERS_PAGE)
    await installKernel(page)
    await page.goto("/")
    await startSession(page, runtime.project)
    await request.post(slots, { data: { [COMPUTER_SLOT]: name } })
    await send(page, DESKTOP_PROMPT)
    await expectTabCount(page, (scope) => scope.locator('[data-testid="computer-tab"]'), 1)
    await expectFrames(page)
    await chooseTab(page, (scope) => scope.locator('[data-testid="chat-tab"]'))
    await expect(page.getByText(DESKTOP_REPLY, { exact: true }).filter({ visible: true })).toBeVisible()

    await watcher.goto(`${COMPUTERS_PAGE}/self/${name}`)
    await watcher.getByRole("tab", { name: DESKTOP_TAB, exact: true }).click()
    await expectFrames(watcher)
    const owner = watcher.getByTestId("desktop-owner")

    await agentClicks(page, 1, "succeeded")
    await expect(watcher.getByText(AGENT_CLICKED, { exact: true })).toBeVisible()
    await expect(owner).toHaveAttribute("data-owner", "unclaimed")

    await desktopOf(watcher).click()
    await expect(owner).toHaveAttribute("data-owner", "user")
    await expect(watcher.getByText(AGENT_CLICKED, { exact: true })).toBeHidden()
    await agentClicks(page, 2, "failed")
    await expect(page.getByTestId("tool-card").filter({ visible: true }).last()).toContainText(USER_CONTROLS)
    await expect(watcher.getByText(AGENT_CLICKED, { exact: true })).toBeHidden()

    await owner.click()
    await expect(owner).toHaveAttribute("data-owner", "unclaimed")
    await agentClicks(page, 3, "succeeded")
    await expect(watcher.getByText(AGENT_CLICKED, { exact: true })).toBeVisible()
  } finally {
    await request.post(slots, { data: { [COMPUTER_SLOT]: null } })
    await watcher.close()
    await removeComputer(page, name)
  }
})

const desktopOf = (page: Page) => page.locator(`canvas[aria-label="${DESKTOP_LABEL}"]`).filter({ visible: true })

/** Expects the desktop on `page` to have drawn a frame. */
async function expectFrames(page: Page) {
  await expect(desktopOf(page)).toHaveAttribute("data-frame", /^\d+$/)
}

async function send(page: Page, prompt: string) {
  await page.getByTestId("prompt").filter({ visible: true }).fill(prompt)
  await page.getByTestId("send").filter({ visible: true }).click()
}

/** Asks the agent for its `count`th click, and expects its call to end `status`. */
async function agentClicks(page: Page, count: number, status: "succeeded" | "failed") {
  await send(page, DESKTOP_CLICK_PROMPT)
  await expect(page.getByText(DESKTOP_CLICK_REPLY, { exact: true }).filter({ visible: true })).toHaveCount(count)
  await expect(page.getByTestId("tool-card").filter({ visible: true }).last()).toHaveAttribute("data-status", status)
}

/** Sets the session to ask before calls that need approval, since the e2e server runs with `--yolo`. A phone keeps
 * the pickers in the session settings dialog. */
async function askBeforeCalls(page: Page) {
  const settings = page.getByRole("button", { name: SESSION_SETTINGS, exact: true }).filter({ visible: true })
  const phone = await settings.isVisible()
  if (phone) await settings.click()
  const picker = page.getByTestId(PERMISSIONS_PICKER).filter({ visible: true })
  await picker.click()
  await page.getByRole("option", { name: ASK_MODE, exact: true }).click()
  await expect(picker).toHaveText(ASK_MODE)
  if (phone) await page.keyboard.press("Escape")
}

/** Allows the one ask `card` shows, which must be the only one on the page. */
async function allowOnce(card: Locator) {
  await expect(card).toBeVisible()
  await expect(card.page().getByTestId("permission-card")).toHaveCount(1)
  await card.locator('[data-kind="allow_once"]').click()
  await expect(card).toBeHidden()
}

async function installKernel(page: Page) {
  const runtimeCard = page.getByTestId("computers-runtime")
  const create = page.getByTestId("computer-new")
  await expect(runtimeCard.or(page.locator('[data-testid="computer-new"]:enabled'))).toBeVisible()
  if (await runtimeCard.isVisible()) {
    await expect(create).toBeDisabled()
    await page.getByTestId("computers-download-kernel").click()
    await expect(runtimeCard).toBeHidden()
  }
  await expect(create).toBeEnabled()
}

async function createAndUse(page: Page, name: string, terminalTab: string) {
  await installKernel(page)
  const create = page.getByTestId("computer-new")
  await create.click()
  await page.getByTestId("computer-create-name").fill(name)
  await page.getByTestId("computer-create-submit").click()
  await expect(page.getByTestId("computer-create-dialog")).toBeHidden()
  const row = page.locator(`[data-testid="computer-row"][data-computer="${name}"]`)
  await expect(row.getByTestId("computer-state")).toHaveAttribute("data-state", "running")

  await row.getByTestId("computer-open-terminal").click()
  const tab = page.locator(terminalTab).filter({ visible: true })
  await expect(tab).toBeVisible()
  await page.getByTestId("terminal-screen").click()
  await expect(page.locator(".xterm-helper-textarea")).toBeFocused()
  await page.keyboard.type(TYPED)
  await page.keyboard.press("Enter")
  await expect(page.locator(".xterm-rows")).toContainText(TYPED)
  await page.keyboard.type("exit")
  await page.keyboard.press("Enter")
  await expect(tab).toHaveAttribute("data-exited", "true")
  await page.getByTestId("close-terminal").filter({ visible: true }).click()
  await expectTabCount(page, (scope) => scope.locator(terminalTab), 0)

  await page.goto(COMPUTERS_PAGE)
  await row.getByTestId("computer-stop").click()
  await expect(row.getByTestId("computer-start")).toBeVisible()
  await row.getByTestId("computer-menu").click()
  await page.getByTestId("computer-remove").click()
  await page.getByTestId("computer-remove-confirm").click()
  await expect(row).toBeHidden()
}
