import { test, expect, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { chatAction } from "./menus"
import { openManage } from "./settings"
import { REDUCED_EFFECTS } from "../src/components/effects"
import { PHONE_LAYOUT_PX } from "../src/lib/breakpoints"
import { showProjectList, startSession } from "./actions"

const SHORT_VIEWPORT_PX = 420
const FILLER_PX = 2_000
const DESCRIPTION_LINES = 80
/** Small moves, so the pointer passes over everything between the row and its card. */
const POINTER_STEPS = 20
const LEAVE_PX = 40
const BODY = "[data-slot$='-body']"
const FOLDED_BAR_MAX_PX = 120
const DRAFT = "half-typed label"
const LIGHT_SCRIM = "rgba(0, 0, 0, 0.04)"
const CLOCK_TICKS = 20
/** Keeps an animation at its start, where a menu is while a quick press ends. */
const STANDSTILL = 0
const PRESS_MS = 60
const exec = promisify(execFile)

type Runtime = { binary: string; env: Record<string, string>; project: string }

async function fixture(name: string) {
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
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

async function signIn(page: Page, runtime: Runtime, cwd: string) {
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, cwd)
  return new URL(page.url()).pathname
}

async function shorten(page: Page) {
  const { width } = page.viewportSize()!
  await page.setViewportSize({ width, height: SHORT_VIEWPORT_PX })
}

/** Makes `body` taller than its overlay can show, for surfaces whose real content is short. */
async function pad(body: Locator) {
  await body.evaluate((element, height) => {
    const filler = document.createElement("div")
    filler.style.height = `${height}px`
    filler.style.flexShrink = "0"
    element.append(filler)
  }, FILLER_PX)
}

async function scrollToEnd(body: Locator) {
  await expect.poll(() => body.evaluate((element) => element.scrollHeight > element.clientHeight)).toBe(true)
  await body.evaluate((element) => element.scrollTo(0, element.scrollHeight))
}

/** Scrolls `body` to its end and expects every one of `pinned` to stay whole on screen. */
async function expectPinned(body: Locator, pinned: Locator[]) {
  await scrollToEnd(body)
  await expect.poll(() => body.evaluate((element) => element.scrollTop)).toBeGreaterThan(0)
  for (const locator of pinned) await expect(locator).toBeInViewport({ ratio: 1 })
}

async function tallCard(page: Page, name: string) {
  const { runtime, root } = await fixture(name)
  const session = await signIn(page, runtime, root)
  await page.goto(`${session}?panel=changes`)
  await page.getByRole("button", { name: "More Actions…", exact: true }).click()
  await page.getByRole("menuitem", { name: "Open Board", exact: true }).click()
  const backlog = page.getByRole("region", { name: "Backlog", exact: true })
  await backlog.getByRole("button", { name: "Add card to Backlog", exact: true }).click()
  const title = backlog.getByRole("textbox", { name: "New card in Backlog", exact: true })
  await title.fill("Tall card")
  await title.press("Enter")
  await backlog.getByTestId("board-card").getByRole("button", { name: "Tall card", exact: true }).click()
  const dialog = page.getByRole("dialog", { name: "Edit card", exact: true })
  const lines = Array.from({ length: DESCRIPTION_LINES }, (_, index) => `Step ${index + 1}`).join("\n\n")
  await dialog.getByRole("textbox", { name: "Description", exact: true }).fill(lines)
  await dialog.getByRole("tab", { name: "Preview", exact: true }).click()
  await shorten(page)
  return dialog
}

async function expectFolded(overlay: Locator, toggle: Locator) {
  await expect(toggle).toHaveAttribute("aria-expanded", "false")
  await expect(toggle).toBeFocused()
  await expect.poll(async () => (await overlay.boundingBox())!.height).toBeLessThan(FOLDED_BAR_MAX_PX)
}

test("a card's dialog keeps its title, close button and actions on screen while its description scrolls", async ({ page }, info) => {
  const dialog = await tallCard(page, `sticky-card-${info.project.name}`)
  await expectPinned(dialog.locator(BODY), [
    dialog.getByRole("heading", { name: "Edit card", exact: true }),
    dialog.getByRole("button", { name: "Close", exact: true }),
    dialog.getByRole("button", { name: "Save", exact: true }),
  ])
})

test("the session controls keep their title and close button on screen while their body scrolls", async ({ page }, info) => {
  const { runtime, root } = await fixture(`sticky-controls-${info.project.name}`)
  await signIn(page, runtime, root)
  await shorten(page)
  await chatAction(page, "open-controls", page.viewportSize()!.width < PHONE_LAYOUT_PX)
  const panel = page.getByTestId("controls-panel")
  await expectPinned(page.getByTestId("controls-body"), [
    panel.getByRole("heading", { name: "Session controls", exact: true }),
    panel.getByRole("button", { name: "Close session controls", exact: true }),
  ])
})

test("the devices page keeps its way back and the server pages' navigation on screen while its list scrolls", async ({ page }, info) => {
  const { runtime, root } = await fixture(`sticky-devices-${info.project.name}`)
  await signIn(page, runtime, root)
  await openManage(page)
  await page.getByTestId("open-devices").click()
  const body = page.getByRole("main")
  await expect(body.getByTestId("pair-device")).toBeVisible()
  await shorten(page)
  await pad(body)
  await expectPinned(body, [
    page.getByRole("button", { name: "Workspace", exact: true }),
    page.getByRole("navigation", { name: "Server", exact: true }),
  ])
})

test("the inline tree opens a project removal dialog that keeps its actions visible while scrolling", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "this test uses hover")
  const name = `sticky-project-${info.project.name}`
  const { runtime, root } = await fixture(name)
  await signIn(page, runtime, root)
  await shorten(page)
  const picker = await showProjectList(page)
  const row = picker.getByTestId("project-item").filter({ has: page.getByTestId("project").filter({ hasText: name }) })
  await row.getByTestId("project").hover()
  await row.getByTestId("project-actions").click()
  await page.getByTestId("remove-project").click()
  const dialog = page.getByTestId("remove-project-dialog")
  const body = dialog.locator(BODY)
  await pad(body)
  await expectPinned(body, [
    dialog.getByRole("heading").first(),
    dialog.getByRole("button", { name: "Cancel", exact: true }),
  ])
})

test("a right click low on the page leaves its menu open when the button goes up", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "a phone holds a finger down")
  const name = `quick-click-${info.project.name}`
  const { runtime, root } = await fixture(name)
  await signIn(page, runtime, root)
  await shorten(page)
  const project = (await showProjectList(page)).getByTestId("project").filter({ hasText: name })
  await project.scrollIntoViewIfNeeded()
  await page.evaluate((attribute) => document.documentElement.toggleAttribute(attribute, true), REDUCED_EFFECTS)
  const cdp = await page.context().newCDPSession(page)
  await cdp.send("Animation.enable")
  await cdp.send("Animation.setPlaybackRate", { playbackRate: STANDSTILL })
  await project.click({ button: "right", delay: PRESS_MS })
  const menu = page.getByRole("menu")
  await expect(menu).toBeVisible()
  expect((await menu.boundingBox())!.y, "items are beside the pointer").toBeLessThan((await project.boundingBox())!.y)
})

test("a session row's card stays open while the pointer moves onto it, and closes when the pointer leaves", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "a phone has no hover")
  const { runtime, root } = await fixture(`hover-card-${info.project.name}`)
  await signIn(page, runtime, root)
  const row = page.getByTestId("session-row").first()
  const box = (await row.boundingBox())!
  const card = page.locator("[data-slot='hover-card-content']")
  const hover = () => page.mouse.move(box.x + box.width / 2, box.y + box.height / 2)
  await page.clock.install()
  await hover()
  await page.mouse.move(0, 0)
  await page.clock.runFor(1000)
  await expect(card).toHaveCount(0)
  await hover()
  await page.evaluate(() => window.dispatchEvent(new Event("blur")))
  await page.clock.runFor(1000)
  await expect(card).toHaveCount(0)
  await page.mouse.move(0, 0)
  await hover()
  await expect(card).toBeVisible()
  const inside = (await card.boundingBox())!
  await page.mouse.move(inside.x + inside.width / 2, inside.y + inside.height / 2, { steps: POINTER_STEPS })
  await expect(card).toBeVisible()
  await page.mouse.move(inside.x + inside.width + LEAVE_PX, inside.y + inside.height / 2, { steps: POINTER_STEPS })
  await expect(card).toHaveCount(0)
})

test("replacing clock text outside a dialog does not invalidate page styles on every tick", async ({ page }) => {
  await page.goto("/")
  const cdp = await page.context().newCDPSession(page)
  await cdp.send("Performance.enable")
  const recalculations = async () => (await cdp.send("Performance.getMetrics")).metrics.find(({ name }) => name === "RecalcStyleCount")!.value
  const clock = await page.evaluateHandle(() => {
    const clock = document.createElement("span")
    clock.textContent = "0"
    document.body.append(clock)
    void clock.offsetHeight
    return clock
  })
  const before = await recalculations()
  await clock.evaluate((element, ticks) => {
    for (let tick = 1; tick <= ticks; tick++) {
      element.textContent = String(tick)
      void getComputedStyle(document.body).color
    }
  }, CLOCK_TICKS)
  expect(await recalculations() - before).toBeLessThan(CLOCK_TICKS / 2)
})

test("a card's dialog folds to its title over a lighter scrim and unfolds where its description was scrolled", async ({ page }, info) => {
  const dialog = await tallCard(page, `fold-card-${info.project.name}`)
  const body = dialog.locator(BODY)
  await expect(dialog.getByTestId("card-preview")).toContainText(`Step ${DESCRIPTION_LINES}`)
  await scrollToEnd(body)
  const scrolled = await body.evaluate((element) => element.scrollTop)
  expect(scrolled).toBeGreaterThan(0)
  const toggle = dialog.getByRole("button", { name: "Edit card", exact: true })
  await expect(toggle).toHaveAttribute("aria-expanded", "true")

  await toggle.click()
  await expectFolded(dialog, toggle)
  for (const hidden of [body, dialog.getByRole("button", { name: "Save", exact: true }), dialog.getByRole("button", { name: "Copy as Markdown", exact: true })]) await expect(hidden).toBeHidden()
  await expect(dialog.getByRole("button", { name: "Close", exact: true })).toBeVisible()
  await expect(dialog).toHaveAttribute("data-fold", "folded")
  await expect.poll(() => page.locator("[data-slot='dialog-overlay']").evaluate((overlay) => getComputedStyle(overlay).backgroundColor)).toBe(LIGHT_SCRIM)

  await page.keyboard.press("Tab")
  await expect(dialog.getByRole("button", { name: "Close", exact: true })).toBeFocused()
  await page.keyboard.press("Tab")
  await expect(toggle).toBeFocused()
  await page.keyboard.press("Space")
  await expect(toggle).toHaveAttribute("aria-expanded", "true")
  await expect(body).toBeVisible()
  await expect.poll(() => body.evaluate((element) => element.scrollTop)).toBe(scrolled)
  await expect(dialog.getByTestId("card-preview")).toContainText(`Step ${DESCRIPTION_LINES}`)
})

test("a sheet and the dialog over it fold on their own, keep the draft, and open expanded again", async ({ page }, info) => {
  const { runtime, root } = await fixture(`fold-sheet-${info.project.name}`)
  await signIn(page, runtime, root)
  await openManage(page)
  await page.getByTestId("open-webhooks").click()
  const sheet = page.getByRole("dialog", { name: "Webhooks", exact: true })
  const sheetToggle = sheet.getByRole("button", { name: "Webhooks", exact: true })
  await sheet.getByTestId("new-webhook").click()
  const create = page.getByRole("dialog", { name: "New token", exact: true })
  const label = create.getByRole("textbox", { name: "Label", exact: true })
  await label.fill(DRAFT)
  const createToggle = create.getByRole("button", { name: "New token", exact: true })

  await createToggle.click()
  await expectFolded(create, createToggle)
  await expect(label).toBeHidden()
  await expect(create.getByTestId("save-webhook")).toBeHidden()
  await page.keyboard.press("Enter")
  await expect(createToggle).toHaveAttribute("aria-expanded", "true")
  await expect(label).toHaveValue(DRAFT)
  await expect(page.getByRole("dialog", { name: "Token created", exact: true })).toHaveCount(0)

  await createToggle.click()
  await page.keyboard.press("Escape")
  await expect(create).toHaveCount(0)
  await expect(sheet).toBeVisible()
  await expect(sheetToggle).toHaveAttribute("aria-expanded", "true")

  await sheetToggle.click()
  await expectFolded(sheet, sheetToggle)
  await expect(sheet.getByTestId("new-webhook")).toBeHidden()
  const bar = (await sheet.boundingBox())!
  expect([Math.round(bar.y), Math.round(bar.x + bar.width)]).toEqual([0, page.viewportSize()!.width])
  await page.keyboard.press("Escape")
  await expect(sheet).toHaveCount(0)
  await openManage(page)
  await page.getByTestId("open-webhooks").click()
  await expect(sheetToggle).toHaveAttribute("aria-expanded", "true")
  await expect(sheet.getByTestId("new-webhook")).toBeVisible()
})
