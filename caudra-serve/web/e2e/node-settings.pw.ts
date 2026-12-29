import { expect, test, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { NO_PROJECT, SECRET_SET, SECRET_UNSET, STALE } from "../client/src/settings/form"
import { startSession } from "./actions"
import { openServerPage } from "./settings"
import { stepBackUnderHeaders } from "./sticky"

const exec = promisify(execFile)
const USER_AGENT = "web.user_agent"
const PRIVATE_HOSTS = "web.allow_private_hosts"
const THEME = "ui.theme"
const PROJECT_THEME = "light"
const EXA_KEY = "websearch.exa.api_key"
const FIRST_SECTION = "/nodes/self/settings/web"
const WEBSEARCH_SECTION = "/nodes/self/settings/websearch"
const UI_SECTION = "/nodes/self/settings/ui"
const GLOBAL = "Global"
const RENDER_FALLBACK = "Render sparse pages in the browser"
const WEBSEARCH_MODE = "How backends answer"
const PROJECT = "Project"
const SCHEMA = "/api/n/self/manage/settings/schema"
const SETTINGS = "/api/n/self/manage/settings"
const CONFIG_VERSION = 9
const CANARY = "sk-e2e-canary-0123456789"
const FLASH_DURATION = "ui.flash_duration_ms"
/** Below the 40rem from which the node's header keeps its first row in sight. */
const LOW_WINDOW_PX = 500
const path = (page: Page) => new URL(page.url()).pathname
const field = (page: Page, key: string) => page.getByRole("main").getByTestId(`settings-field-${key}`)

async function signIn(page: Page) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
}

/** Sets the user agent on `page`'s settings form and saves it. */
async function saveUserAgent(page: Page, value: string) {
  await field(page, USER_AGENT).getByRole("textbox").fill(value)
  await page.getByTestId("settings-save").click()
}

/** Puts the user agent back to its default, so later specs see the file as it was. */
async function resetUserAgent(page: Page) {
  await page.goto(FIRST_SECTION)
  const row = field(page, USER_AGENT)
  await row.getByTestId("settings-reset").click()
  await page.getByTestId("settings-save").click()
  await expect(row.getByTestId("settings-source")).toHaveCount(0)
}

test("Server settings opens this node's first section, and a saved change survives a reload", async ({ page }) => {
  await signIn(page)
  await openServerPage(page, "server-settings")
  await expect.poll(() => path(page)).toBe(FIRST_SECTION)
  await expect(page.getByTestId("settings-section-web")).toHaveAttribute("aria-current", "page")
  await expect(page.getByTestId("settings-target")).toContainText("global caudra.toml")

  await saveUserAgent(page, "caudra-e2e/1")
  const row = field(page, USER_AGENT)
  await expect(row.getByTestId("settings-source")).toHaveText(GLOBAL)
  await page.reload()
  await expect(row.getByRole("textbox")).toHaveValue("caudra-e2e/1")
  await expect(row.getByTestId("settings-source")).toHaveText(GLOBAL)

  await resetUserAgent(page)
})

test("a switch turned back leaves nothing to save, and a group of choices is named by its key", async ({ page }) => {
  await signIn(page)
  await page.goto(FIRST_SECTION)

  const toggle = page.getByRole("main").getByRole("switch", { name: RENDER_FALLBACK })
  await toggle.click()
  await expect(page.getByTestId("settings-save")).toBeVisible()
  const prompt = page.waitForEvent("dialog")
  const leaving = page.getByTestId("leave-fleet").click()
  const dialog = await prompt
  expect(dialog.message()).toContain("caudra.toml")
  await dialog.dismiss()
  await leaving
  await expect(page.getByTestId("settings-save")).toBeVisible()
  await toggle.click()
  await expect(page.getByTestId("settings-save-bar")).toHaveCount(0)

  await page.goto(WEBSEARCH_SECTION)
  await expect(page.getByRole("main").getByRole("radiogroup", { name: WEBSEARCH_MODE })).toBeVisible()
})

test("a save over another editor's change is refused, and Reload shows theirs", async ({ page, context }) => {
  await signIn(page)
  await page.goto(FIRST_SECTION)
  await expect(field(page, USER_AGENT)).toBeVisible()

  const other = await context.newPage()
  await other.goto(FIRST_SECTION)
  await saveUserAgent(other, "theirs/1")
  await expect(field(other, USER_AGENT).getByTestId("settings-source")).toHaveText(GLOBAL)
  await other.close()

  await saveUserAgent(page, "mine/1")
  await expect(page.getByTestId("settings-conflict")).toContainText(STALE)
  await page.getByTestId("settings-reload").click()
  await expect(page.getByTestId("settings-conflict")).toHaveCount(0)
  await expect(field(page, USER_AGENT).getByRole("textbox")).toHaveValue("theirs/1")

  await resetUserAgent(page)
})

test("a web search key is never shown: it goes only to the node's file, and reads back as set", async ({ page }) => {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const global = join(runtime.env.XDG_CONFIG_HOME, runtime.env.CAUDRA_NAMESPACE, "caudra.toml")
  const answers: string[] = []
  const sent: unknown[] = []
  page.on("request", (request) => { if (new URL(request.url()).pathname === SETTINGS && request.method() === "PATCH") sent.push(request.postDataJSON()) })
  page.on("response", async (response) => {
    if ([SETTINGS, SCHEMA].includes(new URL(response.url()).pathname)) answers.push(await response.text())
  })
  await signIn(page)
  await page.goto(WEBSEARCH_SECTION)

  const row = field(page, EXA_KEY)
  await expect(row.getByTestId("settings-secret-state")).toHaveText(SECRET_UNSET)
  await expect(row.getByTestId("settings-reset")).toHaveCount(0)
  await row.getByTestId("settings-secret-replace").click()
  const input = row.getByTestId("settings-secret-input")
  await expect(input).toHaveAttribute("type", "password")
  await expect(input).toHaveValue("")
  await input.fill(CANARY)
  await page.getByTestId("settings-save").click()

  await expect(row.getByTestId("settings-secret-state")).toHaveText(SECRET_SET)
  await expect(row.getByTestId("settings-source")).toHaveText(GLOBAL)
  expect(sent).toEqual([{ edits: [{ op: "set", key: EXA_KEY, value: CANARY }] }])
  expect(await readFile(global, "utf8")).toContain(CANARY)
  await page.reload()
  await expect(row.getByTestId("settings-secret-state")).toHaveText(SECRET_SET)
  await expect(page.getByRole("main")).not.toContainText(CANARY)

  await row.getByTestId("settings-secret-clear").click()
  await page.getByTestId("settings-save").click()
  await expect(row.getByTestId("settings-secret-state")).toHaveText(SECRET_UNSET)
  expect(await readFile(global, "utf8")).not.toContain(CANARY)
  expect(answers.length).toBeGreaterThan(0)
  for (const answer of answers) expect(answer).not.toContain(CANARY)
})

test("a save keeps an edit made while it was on its way, and a list item keeps focus while typed", async ({ page }) => {
  let release = () => {}
  const held = new Promise<void>((resolve) => { release = resolve })
  await page.route((url) => url.pathname === SETTINGS, async (route) => {
    if (route.request().method() === "PATCH") await held
    await route.fallback()
  })
  await signIn(page)
  await page.goto(FIRST_SECTION)

  await field(page, USER_AGENT).getByRole("textbox").fill("sent/1")
  await page.getByTestId("settings-save").click()
  const hosts = field(page, PRIVATE_HOSTS)
  await hosts.getByPlaceholder("Add an item").fill("a")
  await hosts.getByRole("button", { name: "Add item", exact: true }).click()
  const item = hosts.getByRole("textbox", { name: "Item 1", exact: true })
  await item.click()
  await item.pressSequentially(".example")
  await expect(item).toBeFocused()
  await expect(item).toHaveValue("a.example")
  release()

  await expect(field(page, USER_AGENT).getByTestId("settings-source")).toHaveText(GLOBAL)
  await expect(item).toHaveValue("a.example")
  await expect(page.getByTestId("settings-save")).toContainText("1")
  await page.getByTestId("settings-discard").click()
  await expect(hosts.getByRole("textbox", { name: "Item 1", exact: true })).toHaveCount(0)

  await page.unroute((url) => url.pathname === SETTINGS)
  await resetUserAgent(page)
})

test("a chosen project shows the values its file sets beside the global ones it leaves editable", async ({ page }, info) => {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const name = `settings-project-${info.project.name}`
  const root = join(runtime.project, name)
  await mkdir(join(root, ".caudra"), { recursive: true })
  await writeFile(join(root, ".caudra", "caudra.toml"), `version = ${CONFIG_VERSION}\n[ui]\ntheme = "${PROJECT_THEME}"\n`)
  await signIn(page)
  await startSession(page, root)
  await page.goto(UI_SECTION)

  const row = field(page, THEME)
  const projectValue = row.getByTestId("settings-project-value")
  await expect(page.getByTestId("settings-project")).toHaveAccessibleName("Compare project overrides")
  await expect(page.getByTestId("node-settings")).toContainText("Read-only")
  await expect(projectValue).toHaveCount(0)
  await page.getByTestId("settings-project").click()
  await page.getByRole("option", { name, exact: true }).click()
  await expect(projectValue).toContainText(PROJECT_THEME)
  await expect(row.getByTestId("settings-source").filter({ hasText: PROJECT })).toHaveCount(0)
  await expect(row.getByRole("textbox")).not.toHaveValue(PROJECT_THEME)

  await page.getByTestId("settings-project").click()
  await page.getByRole("option", { name: NO_PROJECT, exact: true }).click()
  await expect(projectValue).toHaveCount(0)
})

test("a control stepped back to from the keyboard comes out from under the node's header and the section bar", async ({ page }) => {
  await signIn(page)
  await page.goto(UI_SECTION)
  const input = field(page, FLASH_DURATION).locator("input")
  await expect(input).toBeVisible()

  await stepBackUnderHeaders(page, input)
})

test("in a low window the node's name and picker scroll away, and come back when the keyboard reaches them", async ({ page }) => {
  await signIn(page)
  await page.setViewportSize({ width: page.viewportSize()!.width, height: LOW_WINDOW_PX })
  await page.goto(UI_SECTION)
  const picker = page.getByTestId("node-picker")
  const help = page.getByTestId("node-header").getByRole("button", { name: /^Help with/ })
  const input = field(page, FLASH_DURATION).locator("input")
  await expect(picker).toBeInViewport()
  await input.focus()
  await expect(picker).not.toBeInViewport()
  await page.getByTestId("node-section-overview").focus()
  await expect(picker).not.toBeInViewport()
  const place = await input.boundingBox()

  for (const control of [picker, help]) {
    await page.keyboard.press("Shift+Tab")
    await expect(control).toBeFocused()
    await expect(control).toBeInViewport({ ratio: 1 })
  }

  expect(await input.boundingBox()).toEqual(place)
})
