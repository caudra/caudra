import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { basename, join } from "node:path"
import { promisify } from "node:util"

import { RENAME_SESSION } from "../client/src/sessions/rename"
import { ALL_TABS, APP_MENU, SESSION_MENU, TAB_SWITCHER } from "../src/lib/menu-labels"
import { PHONE_LAYOUT_PX } from "../src/lib/breakpoints"
import { HIDE_KEYBOARD, SHOW_KEYBOARD } from "../src/terminal/extra-keys"
import { ENTER_LABEL } from "../src/terminal/terminal-keys"
import { finger } from "./finger"
import { MOBILE_PROMPT, MOBILE_REPLY_START, MOBILE_WIDE_LINE, UNSCRIPTED_REPLY } from "./model"
import { barTabs, chooseTab, closeTabList, openNewTab, tabsOf } from "./tabs"
import { startSession } from "./actions"

const exec = promisify(execFile)
const PHONES = ["phone", "phone-small"]
/** Only the desktop's chat lane is wide enough for a diff's sides next to each other. */
const SIDE_BY_SIDE = "Side by side"
const KEYBOARD_HEIGHT_RATIO = 0.55
/** How far a finger drags the transcript, well past the slop that tells a drag from a tap. */
const DISMISS_DRAG_PX = 40
const MIN_TOUCH_TARGET = 44
const BORDER_PX = 1
const LANDSCAPE_TABLET_HEIGHT = 768
const ARCHIVE = /^Archive/
/** Two turns, the fewest that draw the turn gutter. */
const GUTTER_PROMPTS = ["First turn for the gutter.", "Second turn for the gutter."]
/** The gutter's width under a fine pointer, whose middle the numbers keep under a finger. */
const FINE_GUTTER_PX = 24
/** Glyphs land on fractional pixels. */
const DIGIT_SLACK_PX = 1

type CspWindow = Window & { violations: string[] }

async function signIn(page: Page, cwd: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, cwd)
}

const noPageScroll = (page: Page) => page.evaluate(() => document.documentElement.scrollWidth <= innerWidth && document.body.scrollWidth <= innerWidth)

test("phone and tablet layouts keep every flow on screen and reachable by touch", async ({ page, context }, info) => {
  test.setTimeout(120_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const phone = PHONES.includes(info.project.name)
  const phoneLayout = page.viewportSize()!.width < PHONE_LAYOUT_PX
  const touch = info.project.use.hasTouch === true
  const shot = (name: string) => page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-mobile-${name}.png`), animations: "disabled" })
  const root = join(runtime.project, `mobile-${info.project.name}`)
  const git = (...args: string[]) => exec("git", args, { cwd: root, env: runtime.env })
  await mkdir(root, { recursive: true })
  await writeFile(join(root, "wide.ts"), `${MOBILE_WIDE_LINE}\n`)
  await writeFile(join(root, "README.md"), "# Phone fixture\n")
  await git("init", "-b", "mobile-test")
  await git("-c", "user.name=Mobile test", "-c", "user.email=mobile@example.invalid", "-c", "commit.gpgsign=false", "commit", "--allow-empty", "-m", "test: empty")
  await git("add", ".")
  await git("-c", "user.name=Mobile test", "-c", "user.email=mobile@example.invalid", "-c", "commit.gpgsign=false", "commit", "-m", "test: wide fixture")
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  await page.addInitScript(() => {
    (window as unknown as CspWindow).violations = []
    document.addEventListener("securitypolicyviolation", (event) => (window as unknown as CspWindow).violations.push(`${event.violatedDirective} ${event.blockedURI}`))
  })
  await signIn(page, root)
  const image = await page.evaluate(() => {
    const canvas = document.createElement("canvas")
    canvas.width = 640
    canvas.height = 360
    const context = canvas.getContext("2d")!
    context.fillStyle = "#184f46"
    context.fillRect(0, 0, 640, 360)
    context.fillStyle = "#eef4ee"
    context.font = "bold 36px sans-serif"
    context.fillText("Phone fixture", 40, 65)
    return canvas.toDataURL("image/png").split(",")[1]
  })
  await writeFile(join(root, "mobile-fixture.png"), Buffer.from(image, "base64"))
  await page.getByTestId("prompt").fill(MOBILE_PROMPT)
  await page.getByTestId("send").click()
  await expect(page.getByTestId("message-list").getByText(MOBILE_REPLY_START)).toBeVisible({ timeout: 45_000 })
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
  for (const group of await page.getByTestId("work-group").all()) {
    const trigger = group.getByRole("button").first()
    if ((await trigger.getAttribute("aria-expanded")) === "false") await trigger.click()
  }
  await expect(page.getByTestId("change-diff").first()).toBeVisible()
  expect.soft(await noPageScroll(page), "no page-level horizontal scroll").toBe(true)
  const code = page.getByTestId("code-block").filter({ hasText: "wideLine" }).last().locator("pre")
  await code.scrollIntoViewIfNeeded()
  expect.soft(await code.evaluate((element) => element.scrollWidth > element.clientWidth && element.getBoundingClientRect().right <= innerWidth)).toBe(true)
  const table = page.locator("table").last()
  await table.scrollIntoViewIfNeeded()
  expect.soft(await table.evaluate((element) => element.parentElement!.getBoundingClientRect().right <= innerWidth)).toBe(true)
  if (phone) expect.soft(await table.evaluate((element) => element.parentElement!.scrollWidth > element.parentElement!.clientWidth)).toBe(true)
  await shot("timeline")
  const diff = page.getByTestId("change-diff").first()
  await diff.scrollIntoViewIfNeeded()
  await expect.soft(diff.getByRole("button", { name: SIDE_BY_SIDE, exact: true })).toHaveCount(info.project.name === "desktop" ? 1 : 0)
  await shot("diff")
  const openImage = page.getByRole("button", { name: /^Open image/ }).first()
  await openImage.scrollIntoViewIfNeeded()
  await openImage.click()
  const dialog = page.getByRole("dialog").filter({ has: page.getByTestId("image-stage") })
  await expect(dialog.getByRole("button", { name: "Download", exact: true })).toBeEnabled()
  const box = (await page.getByTestId("image-stage").boundingBox())!
  const session = await context.newCDPSession(page)
  const points = (distance: number) => [
    { x: box.x + box.width / 2 - distance, y: box.y + box.height / 2, id: 1 },
    { x: box.x + box.width / 2 + distance, y: box.y + box.height / 2, id: 2 },
  ]
  await session.send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: points(40) })
  await session.send("Input.dispatchTouchEvent", { type: "touchMove", touchPoints: points(80) })
  await session.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] })
  await expect.soft(dialog).toContainText("200%")
  await shot("lightbox")
  await session.detach()
  await page.keyboard.press("Escape")
  await expect.soft(openImage).toBeFocused()

  const viewport = page.viewportSize()!
  await page.setViewportSize({ width: viewport.width, height: Math.round(viewport.height * KEYBOARD_HEIGHT_RATIO) })
  await page.getByTestId("prompt").focus()
  await page.getByTestId("prompt").fill("Typing with the keyboard open")
  const send = (await page.getByTestId("send").boundingBox())!
  expect.soft(send.y + send.height).toBeLessThanOrEqual(viewport.height * KEYBOARD_HEIGHT_RATIO)
  if (phoneLayout) {
    await expect.soft(page.getByRole("tablist", { name: "Open tabs", exact: true })).toBeHidden()
    await expect.soft(page.getByRole("navigation", { name: "Workspace", exact: true })).toBeHidden()
  }
  await shot("keyboard")
  await page.getByTestId("prompt").fill("")
  await page.setViewportSize(viewport)
  if (phoneLayout) {
    expect.soft((await page.getByRole("navigation", { name: "Workspace", exact: true }).boundingBox())!.height).toBeLessThanOrEqual(MIN_TOUCH_TARGET + BORDER_PX)
    expect.soft((await page.getByRole("tablist", { name: "Open tabs", exact: true }).boundingBox())!.height).toBeLessThan(2 * MIN_TOUCH_TARGET)
  }
  if (touch) {
    const prompt = page.getByTestId("prompt")
    const list = (await page.getByTestId("message-list").filter({ visible: true }).boundingBox())!
    const [x, y] = [list.x + list.width / 2, list.y + list.height / 2]
    await prompt.focus()
    const drag = await finger(page)
    await drag.hold([x, y], [x, y + DISMISS_DRAG_PX])
    await drag.lift()
    await drag.detach()
    await expect(prompt).not.toBeFocused()
    await prompt.focus()
    if (phoneLayout) await page.getByRole("button", { name: SESSION_MENU, exact: true }).filter({ visible: true }).tap()
    await page.getByTestId("open-controls").filter({ visible: true }).tap()
    await expect(page.getByTestId("controls-panel")).toBeVisible()
    await expect(prompt).not.toBeFocused()
    await page.getByRole("button", { name: "Close session controls", exact: true }).tap()
    await expect(page.getByTestId("controls-panel")).toHaveCount(0)
  }

  await page.goto(`${new URL(page.url()).pathname}?panel=files`)
  const tabs = page.getByRole("navigation", { name: phoneLayout ? "Workspace" : "Right panel", exact: true })
  const tree = page.getByRole("tree", { name: "Worktree files" })
  await expect(tree).toBeVisible()
  await shot("files")
  if (touch) {
    const holdRow = await finger(page)
    const first = tree.getByRole("treeitem").first()
    const expanded = await first.getAttribute("aria-expanded")
    const item = (await first.boundingBox())!
    await holdRow.hold([item.x + item.width / 2, item.y + item.height / 2])
    await expect(page.getByRole("menu")).toBeVisible()
    await holdRow.lift()
    await holdRow.detach()
    await expect(page.getByRole("menu")).toBeVisible()
    await page.keyboard.press("Escape")
    await expect(page.getByRole("menu")).toHaveCount(0)
    expect(await first.getAttribute("aria-expanded")).toBe(expanded)
    await expect(page.getByRole("textbox", { name: /^Editor for / })).toHaveCount(0)
  }
  if (!touch) {
    await expect(tree.locator('[tabindex="0"]')).toHaveCount(1)
    await tree.locator('[tabindex="0"]').focus()
    const items = tree.getByRole("treeitem")
    await expect(items.first()).toBeFocused()
    await page.keyboard.press("End")
    await expect(items.last()).toBeFocused()
    await page.keyboard.press("Home")
    await expect(items.first()).toBeFocused()
    await page.keyboard.press("ArrowDown")
    await expect(items.nth(1)).toBeFocused()
    await expect(tree.locator('[tabindex="0"]')).toHaveCount(1)
    await expect(tree.getByRole("button", { name: /^Actions for / }).first()).toHaveAttribute("tabindex", "-1")
    await page.keyboard.press("Shift+F10")
    await expect(page.getByRole("menu")).toHaveCount(1)
    await expect(page.getByRole("menuitem", { name: "Copy path", exact: true })).toBeVisible()
    await page.keyboard.press("Escape")
    await expect(page.getByRole("menu")).toHaveCount(0)
  }
  if (phoneLayout) {
    const swipe = async () => {
      const cdp = await context.newCDPSession(page)
      for (const [type, x] of [["touchStart", 4], ["touchMove", 120], ["touchEnd", 220]] as const)
        await cdp.send("Input.dispatchTouchEvent", { type, touchPoints: type === "touchEnd" ? [] : [{ x, y: 400, id: 1 }] })
      await cdp.detach()
    }
    await swipe()
    await expect(page).toHaveURL(/panel=chat/)
    await swipe()
    const sidebar = page.getByRole("dialog", { name: "Sidebar" })
    await expect(sidebar).toBeVisible()
    const touchRow = await finger(page)
    const firstRow = sidebar.getByTestId("session-row").first()
    // A pinned row's stand-in gives way to the real row once its actions load, so it can vanish between locate and measure.
    let row = await firstRow.boundingBox()
    await expect.poll(async () => (row ??= await firstRow.boundingBox())).not.toBeNull()
    const { x, y, width, height } = row!
    await touchRow.hold([x + width / 2, y + height / 2])
    await expect(page.getByRole("menuitem", { name: ARCHIVE })).toBeVisible()
    await touchRow.lift()
    await expect(page.getByRole("menuitem", { name: ARCHIVE })).toBeVisible()
    await shot("session-menu")
    await page.keyboard.press("Escape")
    await expect(page.getByRole("menu")).toHaveCount(0)
    await expect(sidebar).toBeVisible()
    const sheet = (await sidebar.boundingBox())!
    const across = (...xs: number[]) => xs.map(x => [sheet.x + sheet.width * x, sheet.y + sheet.height / 2] as const)
    await touchRow.hold(...across(0.8, 0.75, 0.5, 0.3))
    await touchRow.lift()
    await expect(sidebar).toHaveCount(0)
    await touchRow.detach()
    await tabs.getByRole("button", { name: "Files", exact: true }).click()
  }
  await tabs.getByRole("button", { name: "Changes", exact: true }).click()
  await page.getByRole("region", { name: "Changes", exact: true }).getByRole("button", { name: "Git status M wide.ts", exact: true }).click()
  await expect(page.getByLabel("Diff for wide.ts").filter({ visible: true })).toBeVisible()
  await expect.soft(page.getByTestId("center-pane").getByRole("radiogroup", { name: "Diff layout", exact: true })).toHaveCount(phone ? 0 : 1)
  expect.soft(await noPageScroll(page)).toBe(true)
  await shot("changes")
  if (phoneLayout) await tabs.getByRole("button", { name: "Tabs", exact: true }).click()
  await openNewTab(page, "new-browser-tab")
  await expect(page.getByRole("region", { name: "Built-in browser" })).toBeVisible()
  await shot("browser")

  const sent: Buffer[] = []
  page.on("websocket", (socket) => {
    if (socket.url().includes("/api/n/self/terminals/")) socket.on("framesent", ({ payload }) => { if (typeof payload !== "string") sent.push(payload) })
  })
  await openNewTab(page, "new-terminal")
  await expect(page.getByTestId("terminal-screen").filter({ visible: true })).toBeVisible()
  const keys = page.getByRole("group", { name: "Terminal keys" }).filter({ visible: true })
  await shot("terminal")
  if (touch) {
    const terminalField = page.locator(".xterm-helper-textarea").filter({ visible: true })
    const toggle = keys.getByTestId("terminal-keyboard")
    await expect(terminalField).not.toBeFocused()
    await expect(toggle).toHaveAccessibleName(SHOW_KEYBOARD)
    await keys.getByRole("button", { name: "Escape" }).tap()
    await expect(terminalField).not.toBeFocused()
    await toggle.tap()
    await expect(terminalField).toBeFocused()
    await expect(toggle).toHaveAccessibleName(HIDE_KEYBOARD)
    await keys.getByRole("button", { name: "Control" }).tap()
    await expect(terminalField).toBeFocused()
    await expect(keys.getByRole("button", { name: "Control" })).toHaveAttribute("aria-pressed", "true")
    await page.keyboard.type("c")
    await expect(keys.getByRole("button", { name: "Control" })).toHaveAttribute("aria-pressed", "false")
    await keys.getByRole("button", { name: ENTER_LABEL, exact: true }).tap()
    await expect(terminalField).toBeFocused()
    await keys.getByRole("button", { name: "Tab" }).click()
    await keys.getByRole("button", { name: "Up arrow" }).click()
    await expect.poll(() => Buffer.concat(sent).toString("latin1")).toMatch(/\x1b[\s\S]*\x03[\s\S]*\r[\s\S]*\t[\s\S]*\x1b[[O]A/)
    await toggle.tap()
    await expect(terminalField).not.toBeFocused()
    await expect(toggle).toHaveAccessibleName(SHOW_KEYBOARD)
  } else await expect(keys).toHaveCount(0)
  if (phoneLayout) {
    const bar = page.getByRole("tablist", { name: "Open tabs", exact: true })
    await expect(barTabs(page)).toHaveCount(1)
    await expect(bar.getByTestId("home-tab")).toHaveCount(1)
    const list = await tabsOf(page)
    const rows = list.getByRole("tablist", { name: ALL_TABS, exact: true }).getByRole("tab")
    await expect(rows.first()).toBeVisible()
    await expect.poll(async () => await page.getByTestId(TAB_SWITCHER).getAttribute("aria-label") === `${ALL_TABS}, ${await rows.count()}`).toBe(true)
    await expect(list.getByTestId("terminal-tab")).toHaveAttribute("aria-selected", "true")
    await shot("tab-list")
    await list.getByTestId("chat-tab").click()
    await expect(page.getByRole("dialog", { name: ALL_TABS, exact: true })).toHaveCount(0)
    await expect(barTabs(page)).toHaveCount(1)
    await expect(bar.getByTestId("chat-tab")).toHaveAttribute("aria-selected", "true")
    await chooseTab(page, (scope) => scope.getByTestId("terminal-tab"))
    await expect(bar.getByTestId("terminal-tab")).toHaveAttribute("aria-selected", "true")
  }

  if (touch) for (const target of await page.locator("button:visible").all()) {
    const size = await target.boundingBox()
    if (size) expect.soft(Math.min(size.width, size.height), await target.evaluate((element) => element.outerHTML.slice(0, 160))).toBeGreaterThanOrEqual(MIN_TOUCH_TARGET)
  }
  expect.soft(await noPageScroll(page)).toBe(true)
  await page.getByTestId("close-terminal").and(page.getByLabel(`Close ${basename(root)}`, { exact: true })).filter({ visible: true }).click()
  expect(await page.evaluate(() => (window as unknown as CspWindow).violations)).toEqual([])
  expect(errors).toEqual([])
})

test("the phone layout ends at 1024 px", async ({ page }, info) => {
  test.skip(info.project.name !== "tablet", "one landscape tablet run covers the boundary")
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const shot = (name: string) => page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `breakpoint-${name}.png`), animations: "disabled" })
  // The sidebar of a desktop lists its pages under the same name.
  const bottomBar = page.getByRole("navigation", { name: "Workspace", exact: true }).filter({ has: page.getByRole("button", { name: "Tabs", exact: true }) })
  const openPanel = page.getByRole("button", { name: "Open right panel", exact: true })
  await page.setViewportSize({ width: PHONE_LAYOUT_PX - 1, height: LANDSCAPE_TABLET_HEIGHT })
  await signIn(page, runtime.project)
  await expect(bottomBar).toBeVisible()
  await expect(openPanel).toBeHidden()
  const panel = page.getByRole("region", { name: "Workspace panel" })
  await bottomBar.getByRole("button", { name: "Files", exact: true }).click()
  await expect(bottomBar.getByRole("button", { name: "Files", exact: true })).toHaveAttribute("aria-current", "page")
  await expect(panel).toBeVisible()
  expect((await panel.boundingBox())!.width).toBe(PHONE_LAYOUT_PX - 1)
  await expect(panel.getByText("Loading workbench…")).toHaveCount(0)
  expect.soft(await noPageScroll(page)).toBe(true)
  await shot(`${PHONE_LAYOUT_PX - 1}-files`)
  await bottomBar.getByRole("button", { name: "Tabs", exact: true }).click()

  await page.setViewportSize({ width: PHONE_LAYOUT_PX, height: LANDSCAPE_TABLET_HEIGHT })
  await expect(bottomBar).toHaveCount(0)
  await openPanel.click()
  await expect(page.getByRole("navigation", { name: "Right panel", exact: true })).toBeVisible()
  await expect(page.getByTestId("chat-panel")).toBeVisible()
  expect.soft(await noPageScroll(page)).toBe(true)
  await shot(`${PHONE_LAYOUT_PX}-files`)

  for (const [index, text] of GUTTER_PROMPTS.entries()) {
    await page.getByTestId("prompt").fill(text)
    await expect(page.getByTestId("send")).toBeEnabled()
    await page.getByTestId("prompt").press("Enter")
    await expect(page.getByTestId("agent-message").filter({ hasText: UNSCRIPTED_REPLY })).toHaveCount(index + 1)
  }
  const gutter = page.getByRole("navigation", { name: "Conversation turns", exact: true })
  const jumps = gutter.getByRole("button", { name: /^Go to turn / })
  await expect(jumps).toHaveCount(GUTTER_PROMPTS.length)
  const gutterRight = await gutter.evaluate((nav) => nav.getBoundingClientRect().right)
  const prompts = await Promise.all((await page.getByTestId("user-message").all()).map(async (prompt) => (await prompt.boundingBox())!))
  for (const jump of await jumps.all()) {
    const box = (await jump.boundingBox())!
    for (const prompt of prompts) expect(box.x >= prompt.x + prompt.width || box.y >= prompt.y + prompt.height || box.y + box.height <= prompt.y).toBe(true)
    expect(Math.min(box.width, box.height)).toBeGreaterThanOrEqual(MIN_TOUCH_TARGET)
    const digitCenter = await jump.evaluate((button) => {
      const range = document.createRange()
      range.selectNodeContents(button)
      const digits = range.getBoundingClientRect()
      return digits.x + digits.width / 2
    })
    expect(Math.abs(gutterRight - FINE_GUTTER_PX / 2 - digitCenter)).toBeLessThanOrEqual(DIGIT_SLACK_PX)
  }
  expect(await gutter.evaluate((nav) => nav.scrollWidth <= nav.clientWidth)).toBe(true)
  await shot(`${PHONE_LAYOUT_PX}-turn-gutter`)
})

test("with a finger, nothing but a tap on a field raises the keyboard", async ({ page }, info) => {
  test.skip(info.project.use.hasTouch !== true, "only a touch screen has an on-screen keyboard")
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const typing = () => page.evaluate(() => {
    const active = document.activeElement
    return active instanceof HTMLInputElement || active instanceof HTMLTextAreaElement || (active instanceof HTMLElement && active.isContentEditable)
  })
  const root = join(runtime.project, `keyboard-${info.project.name}`)
  await mkdir(root, { recursive: true })
  await signIn(page, root)
  await page.getByTestId("prompt").blur()

  await page.getByRole("button", { name: APP_MENU, exact: true }).tap()
  await page.getByRole("menuitem", { name: "Search everything", exact: true }).tap()
  await expect(page.getByRole("dialog")).toBeVisible()
  expect.soft(await typing(), "the palette").toBe(false)
  await page.keyboard.press("Escape")
  await expect(page.getByRole("dialog")).toHaveCount(0)

  await page.getByRole("button", { name: SESSION_MENU, exact: true }).filter({ visible: true }).tap()
  await page.getByRole("menuitem", { name: RENAME_SESSION, exact: true }).tap()
  await expect(page.getByTestId("rename-session-dialog")).toBeVisible()
  expect.soft(await typing(), "renaming").toBe(false)
  await page.keyboard.press("Escape")

  await openNewTab(page, "new-terminal", true)
  await expect(page.getByTestId("terminal-tab")).toHaveAttribute("aria-selected", "true")
  await expect(page.locator(".xterm-helper-textarea")).toHaveAttribute("autocomplete", "off")
  expect.soft(await typing(), "a new terminal").toBe(false)

  await (await tabsOf(page)).getByTestId("chat-tab").filter({ visible: true }).first().tap()
  expect.soft(await typing(), "the chat").toBe(false)
  await page.getByTestId("prompt").tap()
  expect(await typing()).toBe(true)
  await (await tabsOf(page)).getByTestId("close-terminal").filter({ visible: true }).first().click()
  await closeTabList(page)
})
