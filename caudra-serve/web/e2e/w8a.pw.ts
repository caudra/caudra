import { test, expect } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { basename, join } from "node:path"
import { promisify } from "node:util"

import { ERROR, INFO, LOG_BUTTON, MAPPED_CREATED_LINE, MAPPED_LISTENER_LINE, MAPPED_SOURCE, SAVE_BUTTON, WARNING, addScreenshot, canvasClick, dragArea, grabFixture, openBrowserMenu, openBrowserTab, openScreenshotChoices, shot, showScreencast } from "./grab-page"
import { CITE_FOLLOWUP, CITE_FOLLOWUP_REPLY, CITE_PROMPT, CITE_REPLY } from "./model"
import { startSession } from "./actions"

const exec = promisify(execFile)
const SAVE_MARGIN = { x: 135, y: 28 }
const SELECTED = "Text selected in the built-in browser"
const COPIED_TEXT = "Copied 12 characters"
const WAITING = /, 2 attachments waiting$/

const sessionOf = (url: string) => decodeURIComponent(new URL(url).pathname.split("/")[2] ?? "")

test("browser grabs an element into the composer and shows the page console", async ({ page }, info) => {
  test.setTimeout(120_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const project = join(runtime.project, `w8a-${info.project.name}`)
  const phone = info.project.name !== "desktop"
  await mkdir(project, { recursive: true })
  await exec("git", ["init", "-b", "w8a-test"], { cwd: project, env: runtime.env })
  await writeFile(join(project, "fixture.txt"), "w8a\n")
  const app = await grabFixture()
  const prompts: { prompt: { type: string; text?: string; resource?: { uri: string; text?: string } }[] }[] = []
  const errors: string[] = []
  const grabbed: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const shots: { kind: string; match?: string; selectors: string[] }[] = []
  page.on("websocket", (socket) => socket.on("framereceived", ({ payload }) => {
    if (typeof payload !== "string") return
    if (payload.startsWith('{"type":"screenshot"')) {
      const { area, context } = JSON.parse(payload)
      shots.push({ kind: area.kind, match: context?.match?.selector, selectors: context?.elements.map((element: { selector: string }) => element.selector) ?? [] })
    }
    if (!payload.startsWith('{"type":"grab"')) return
    const message = JSON.parse(payload)
    grabbed.push(message.payload?.selector ?? `error: ${message.error}`)
  }))
  page.on("console", (message) => { if (message.type() === "error" && /Content Security Policy|violates.*directive/i.test(message.text())) errors.push(message.text()) })
  page.on("websocket", (socket) => socket.on("framesent", ({ payload }) => {
    if (typeof payload !== "string" || !payload.includes("session/prompt")) return
    const frame = JSON.parse(payload)
    if (frame.method === "session/prompt") prompts.push(frame.params)
  }))
  try {
    const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
    await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
    await page.evaluate(() => document.addEventListener("securitypolicyviolation", (event) => console.error(`CSP violation: ${event.violatedDirective}`)))
    await startSession(page, project)
    const input = page.getByTestId("prompt")
    await expect(input).toBeVisible()

    await openBrowserTab(page, app.url)
    const grab = page.getByRole("button", { name: "Grab", exact: true })

    const copy = page.frameLocator('iframe[title="DOM browser page"]')
    await expect(copy.locator("#save")).toBeVisible()
    await grab.click()
    await expect(grab).toHaveAttribute("aria-pressed", "true")
    if (!phone) {
      await copy.locator("#save").hover()
      await expect(page.getByTestId("browser-dom-highlight")).toContainText("button#save.save")
      await shot(page, `${info.project.name}-w8a-dom-grabbing`)
      await copy.locator("#log").click({ modifiers: ["Shift"] })
      await copy.locator("#mapped").click({ modifiers: ["Shift"] })
      await expect.poll(() => grabbed).toEqual(["#log", "#mapped"])
      await expect(grab).toHaveAttribute("aria-pressed", "true")
    }
    if (phone) await copy.locator("#save").tap()
    else await copy.locator("#save").click()
    await expect.poll(() => grabbed.at(-1)).toBe("#save")
    await expect(grab).toHaveAttribute("aria-pressed", "false")
    await expect(page.getByTestId("browser-dom-highlight")).toHaveCount(0)
    if (!phone) {
      await page.context().grantPermissions(["clipboard-read", "clipboard-write"])
      await copy.locator("#save").evaluate((element) => getSelection()!.selectAllChildren(element))
      await copy.locator("#save").click({ button: "right" })
      await page.getByRole("menuitem", { name: /^Add selection to / }).click()
      await expect(page.locator("[data-sonner-toast]").filter({ hasText: "Added Selection: Save changes" })).toBeVisible()
      await copy.locator("#save").click({ button: "right" })
      await expect(page.getByRole("menuitem", { name: "Copy link address" })).toHaveCount(0)
      await page.getByRole("menuitem", { name: "Copy text" }).click()
      await expect(page.locator("[data-sonner-toast]").filter({ hasText: COPIED_TEXT })).toBeVisible()
      expect(await page.evaluate(() => navigator.clipboard.readText())).toBe("Save changes")
    }
    const domGrabs = grabbed.length
    await showScreencast(page)

    await canvasClick(page, LOG_BUTTON, phone)
    const consoleName = /^Console, 1 error, 1 warning$/
    const toggle = page.getByRole("button", { name: consoleName })
    if (phone) {
      const menu = await openBrowserMenu(page)
      await expect(menu.getByTestId("console-badge")).toHaveText("2")
      await menu.getByRole("menuitem", { name: consoleName }).click()
    } else {
      await expect(toggle).toBeVisible()
      await expect(page.getByTestId("console-badge")).toHaveText("2")
      await toggle.click()
    }
    const messages = page.getByRole("list", { name: "Console messages" })
    await expect(messages.locator('li[data-level="info"]')).toContainText(INFO)
    await expect(messages.locator('li[data-level="warning"]')).toContainText(WARNING)
    await expect(messages.locator('li[data-level="error"]')).toContainText(ERROR)
    if (!phone) {
      const drawer = page.getByRole("region", { name: "Console" })
      const before = (await drawer.boundingBox())!.height
      const handle = page.getByRole("separator", { name: "Resize console" })
      await handle.focus()
      await handle.press("ArrowUp")
      await expect.poll(async () => (await drawer.boundingBox())!.height).toBeGreaterThan(before)
    }
    await page.getByRole("group", { name: "Console level" }).getByRole("button", { name: "Errors", exact: true }).click()
    await expect(messages.locator("li")).toHaveCount(1)
    await shot(page, `${info.project.name}-w8a-console`)
    await page.emulateMedia({ colorScheme: "dark" })
    await shot(page, `${info.project.name}-w8a-console-dark`)
    await page.emulateMedia({ colorScheme: "light" })
    await messages.getByRole("button", { name: /^Cite error in / }).click()
    await expect(page.locator("[data-sonner-toast]").filter({ hasText: "Added Console error" })).toBeVisible()
    await expect(messages.locator("li"), "citing an error leaves the browser tab in front with its console as it was").toHaveCount(1)
    if (!phone) await expect(page.getByTestId("console-badge")).toHaveText("2")
    if (phone) await page.keyboard.press("Escape")
    else await toggle.click()
    await expect(messages).toHaveCount(0)

    await grab.click()
    await expect(grab).toHaveAttribute("aria-pressed", "true")
    await page.keyboard.press("Escape")
    await expect(grab).toHaveAttribute("aria-pressed", "false")
    await grab.click()
    await expect(page.getByRole("status").filter({ hasText: "add it to the composer" })).toBeVisible()
    await shot(page, `${info.project.name}-w8a-grabbing`)
    if (!phone) {
      await canvasClick(page, LOG_BUTTON, phone, true)
      await expect.poll(() => grabbed.slice(domGrabs)).toEqual(["#log"])
      await expect(grab).toHaveAttribute("aria-pressed", "true")
    }
    await canvasClick(page, SAVE_BUTTON, phone)
    await expect.poll(() => grabbed.at(-1)).toBe("#save")
    const added = page.locator("[data-sonner-toast]").filter({ hasText: /Added .*save.* to / }).last()
    await expect(added).toBeVisible()
    await expect(grab).toHaveAttribute("aria-pressed", "false")
    await page.emulateMedia({ colorScheme: "dark" })
    await shot(page, `${info.project.name}-w8a-grabbed-dark`)
    await page.emulateMedia({ colorScheme: "light" })

    await (await openScreenshotChoices(page)).getByRole("menuitem", { name: "Visible page" }).click()
    await addScreenshot(page)
    await expect(page.locator("[data-sonner-toast]").filter({ hasText: "visible page with its elements" })).toBeVisible()
    await expect.poll(() => shots.map((taken) => taken.kind)).toEqual(["visible"])
    expect(shots[0].selectors).toContain("#save")
    await (await openScreenshotChoices(page)).getByRole("menuitem", { name: "Select area" }).click()
    const selecting = page.getByRole("status").filter({ hasText: "Drag over the page" })
    await expect(selecting).toBeVisible()
    await page.keyboard.press("Escape")
    await expect(selecting).toHaveCount(0)
    await (await openScreenshotChoices(page)).getByRole("menuitem", { name: "Select area" }).click()
    await dragArea(page, { x: SAVE_BUTTON.x - SAVE_MARGIN.x, y: SAVE_BUTTON.y - SAVE_MARGIN.y }, { x: SAVE_BUTTON.x + SAVE_MARGIN.x, y: SAVE_BUTTON.y + SAVE_MARGIN.y })
    await addScreenshot(page)
    const area = page.locator("[data-sonner-toast]").filter({ hasText: "selected area with its elements" })
    await expect(area).toBeVisible()
    await expect.poll(() => shots.map((taken) => taken.kind)).toEqual(["visible", "region"])
    expect(shots[1].match).toBe("#save")
    await shot(page, `${info.project.name}-w8a-screenshot`)
    await area.getByRole("button", { name: "Open chat" }).click()

    const chips = page.getByTestId("context-chip")
    await expect(chips.filter({ hasText: "Console error" })).toHaveCount(1)
    await expect(chips.filter({ hasText: "Screenshot elements" })).toHaveCount(2)
    await expect(page.getByTestId("attachment-chip").filter({ hasText: "Screenshot of" })).toHaveCount(2)
    await expect(chips.filter({ hasText: "Selection:" })).toHaveCount(phone ? 0 : 1)
    await expect(chips.filter({ hasText: /#log/ }).first()).toHaveCount(phone ? 0 : 1)
    await expect(chips.filter({ hasText: /save/ }).first()).toContainText(app.url)
    await expect(chips.filter({ hasText: `${basename(MAPPED_SOURCE)}:${MAPPED_CREATED_LINE} #mapped` })).toHaveCount(phone ? 0 : 1)
    await shot(page, `${info.project.name}-w8a-chips`)
    await input.fill(CITE_FOLLOWUP)
    await input.press("Enter")
    await expect(page.getByText(CITE_FOLLOWUP_REPLY, { exact: true })).toBeVisible()
    const resources = prompts.find((entry) => entry.prompt.some((block) => block.text === CITE_FOLLOWUP))!.prompt.flatMap((block) => block.resource ? [block.resource] : [])
    const elements = resources.filter((resource) => resource.text?.startsWith("Element picked"))
    expect(elements.map((element) => element.uri)).toEqual(elements.map(() => app.url))
    const selector = elements.map((element) => element.text!.match(/^Selector: (.+)$/m)![1]).find((picked) => picked.includes("save"))!
    expect(resources.some((resource) => resource.text?.startsWith(SELECTED))).toBe(!phone)
    const mapped = elements.find((element) => element.text!.includes("Selector: #mapped"))
    if (phone) expect(mapped).toBeUndefined()
    else {
      expect(mapped!.text).toContain(`Created at: ${MAPPED_SOURCE}:${MAPPED_CREATED_LINE}`)
      expect(mapped!.text).toContain(`click → ${MAPPED_SOURCE}:${MAPPED_LISTENER_LINE}`)
      expect(mapped!.text).toContain(`Source lines ${MAPPED_SOURCE}:`)
    }
    const sentSelector = JSON.stringify(selector).slice(1, -1)
    await expect
      .poll(async () =>
        (await readFile(join(process.env.E2E_ARTIFACTS!, "model.jsonl"), "utf8"))
          .split("\n")
          .filter(Boolean)
          .map((line) => JSON.stringify(JSON.parse(line).userMessages ?? []))
          .some((messages) => messages.includes(CITE_FOLLOWUP) && messages.includes(sentSelector) && messages.includes(ERROR))
      )
      .toBe(true)
    expect(errors).toEqual([])
  } finally {
    await app.close()
  }
})

test("Add to session adds a screenshot to the session chosen for the browser tab", async ({ page }, info) => {
  test.setTimeout(120_000)
  test.skip(info.project.name !== "desktop", "Choosing a session works the same on every viewport.")
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const project = join(runtime.project, "w8a-send-to")
  await mkdir(project, { recursive: true })
  await exec("git", ["init", "-b", "w8a-send-to"], { cwd: project, env: runtime.env })
  const app = await grabFixture()
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  try {
    const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
    await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
    await startSession(page, project)
    const input = page.getByTestId("prompt").filter({ visible: true })
    await input.fill(CITE_PROMPT)
    await input.press("Enter")
    await expect(page.getByTestId("agent-message").filter({ hasText: CITE_REPLY })).toBeVisible()
    const first = sessionOf(page.url())

    await openBrowserTab(page, app.url)
    const browserTab = await page.getByRole("tab", { name: /Grab fixture/, selected: true }).locator("..").getAttribute("data-tab-id")
    const sendTo = async () => {
      await (await openBrowserMenu(page)).getByRole("menuitem", { name: /^Add to session/ }).click()
    }
    await sendTo()
    await page.getByRole("menuitem", { name: /^New session in / }).click()
    await expect(page.locator("[data-sonner-toast]").filter({ hasText: "Started a session in" })).toBeVisible()
    await expect(page.locator(`[data-tab-id="${browserTab}"] [role="tab"]`)).toHaveAttribute("aria-selected", "true")
    expect(sessionOf(page.url())).toBe(first)

    await sendTo()
    const checked = page.locator('[role="menuitemradio"][data-session-id][aria-checked="true"]')
    await expect(checked).toHaveCount(1)
    const second = (await checked.getAttribute("data-session-id"))!
    expect([first, ""]).not.toContain(second)
    const firstTitle = (await page.locator(`[role="menuitemradio"][data-session-id="${first}"]`).textContent())!.trim()
    await page.getByRole("menuitem", { name: "Choose session…" }).click()
    const picker = page.getByRole("dialog", { name: "Add to a session" })
    await picker.getByRole("combobox", { name: "Search sessions" }).fill(firstTitle)
    await picker.locator(`[role="option"][data-session-id="${first}"]`).click()
    await expect(picker).toBeHidden()
    await sendTo()
    await expect(page.locator(`[role="menuitemradio"][data-session-id="${first}"]`)).toHaveAttribute("aria-checked", "true")
    await page.keyboard.press("Escape")
    expect(sessionOf(page.url())).toBe(first)

    await (await openScreenshotChoices(page)).getByRole("menuitem", { name: "Visible page" }).click()
    await addScreenshot(page)
    const added = page.locator("[data-sonner-toast]").filter({ hasText: "visible page with its elements" })
    await expect(added).toBeVisible()
    await shot(page, `${info.project.name}-w8a-send-to`)
    await added.getByRole("button", { name: "Open chat" }).click()
    await expect.poll(() => sessionOf(page.url())).toBe(first)
    await expect(page.locator(`[data-testid="chat-tab"][data-session-id="${first}"]`)).toHaveAttribute("aria-selected", "true")
    await expect(page.getByTestId("attachment-chip").filter({ hasText: "Screenshot of" })).toHaveCount(1)
    await expect(page.getByTestId("context-chip").filter({ hasText: "Screenshot elements" })).toHaveCount(1)

    await page.locator(`[data-tab-id="${browserTab}"] [role="tab"]`).click()
    await expect(page.locator(`[data-testid="chat-tab"][data-session-id="${first}"]`)).toHaveAccessibleName(WAITING)
    await shot(page, `${info.project.name}-w8a-chat-waiting`)
    await page.locator(`[data-testid="session-row"][data-session-id="${second}"]`).click()
    await expect.poll(() => sessionOf(page.url())).toBe(second)
    await expect(input).toBeVisible()
    const secondChat = page.locator(`[data-testid="chat"][data-session-id="${second}"]`)
    await expect(secondChat.getByTestId("attachment-chip")).toHaveCount(0)
    await expect(secondChat.getByTestId("context-chip")).toHaveCount(0)
    expect(errors).toEqual([])
  } finally {
    await app.close()
  }
})
