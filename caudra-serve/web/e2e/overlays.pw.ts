import { test, expect, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { chatAction } from "./menus"
import { openSettings } from "./settings"
import { PHONE_LAYOUT_PX } from "../src/lib/breakpoints"

const SHORT_VIEWPORT_PX = 420
const FILLER_PX = 2_000
const DESCRIPTION_LINES = 80
/** Small moves, so the pointer passes over everything between the row and its card. */
const POINTER_STEPS = 20
const LEAVE_PX = 40
const BODY = "[data-slot$='-body']"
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
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  if (!await page.getByTestId("cwd").isVisible()) await page.getByText("Advanced directory", { exact: true }).click()
  await page.getByTestId("cwd").fill(cwd)
  await page.getByTestId("new-session").click()
  await expect(page.getByTestId("prompt")).toBeVisible()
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

/** Scrolls `body` to its end and expects every one of `pinned` to stay whole on screen. */
async function expectPinned(body: Locator, pinned: Locator[]) {
  await expect.poll(() => body.evaluate((element) => element.scrollHeight > element.clientHeight)).toBe(true)
  await body.evaluate((element) => element.scrollTo(0, element.scrollHeight))
  await expect.poll(() => body.evaluate((element) => element.scrollTop)).toBeGreaterThan(0)
  for (const locator of pinned) await expect(locator).toBeInViewport({ ratio: 1 })
}

test("a card's dialog keeps its title, close button and actions on screen while its description scrolls", async ({ page }, info) => {
  const { runtime, root } = await fixture(`sticky-card-${info.project.name}`)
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

test("the devices sheet keeps its title, close button and actions on screen while its list scrolls", async ({ page }, info) => {
  const { runtime, root } = await fixture(`sticky-devices-${info.project.name}`)
  await signIn(page, runtime, root)
  await openSettings(page)
  await page.getByRole("menuitem", { name: /^Devices/ }).click()
  const sheet = page.getByRole("dialog", { name: "Devices", exact: true })
  await expect(sheet.getByTestId("sign-out-all")).toBeVisible()
  await shorten(page)
  const body = sheet.locator(BODY)
  await pad(body)
  await expectPinned(body, [
    sheet.getByRole("heading", { name: "Devices", exact: true }),
    sheet.getByRole("button", { name: "Close", exact: true }),
    sheet.getByTestId("sign-out-all"),
  ])
})

test("the project picker and the dialog that removes a project keep their chrome on screen while they scroll", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "the picker and the dialog are the same on a phone")
  const name = `sticky-project-${info.project.name}`
  const { runtime, root } = await fixture(name)
  await signIn(page, runtime, root)
  await shorten(page)
  await page.getByTestId("scope").filter({ visible: true }).click()
  const picker = page.getByTestId("scope-projects")
  const pickerBody = picker.locator(BODY)
  await pad(pickerBody)
  await expectPinned(pickerBody, [
    picker.locator("[data-slot='popover-header']"),
    picker.getByRole("button", { name: "Close", exact: true }),
  ])
  await pickerBody.evaluate((element) => element.scrollTo(0, 0))
  const row = picker.getByTestId("project-item").filter({ has: page.getByTestId("project").filter({ hasText: name }) })
  await row.hover()
  await row.getByTestId("remove-project").click()
  const dialog = page.getByTestId("remove-project-dialog")
  const body = dialog.locator(BODY)
  await pad(body)
  await expectPinned(body, [
    dialog.getByRole("heading").first(),
    dialog.getByRole("button", { name: "Cancel", exact: true }),
  ])
})

test("the new session dialog keeps its title, close button and start button on screen while its form scrolls", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "a phone opens new sessions in a tab")
  const { runtime, root } = await fixture(`sticky-new-${info.project.name}`)
  await signIn(page, runtime, root)
  await shorten(page)
  await page.getByTestId("sidebar-buttons").getByRole("button", { name: "New session", exact: true }).click()
  const dialog = page.getByRole("dialog", { name: "New session", exact: true })
  const body = dialog.locator(BODY)
  await pad(body)
  await expectPinned(body, [
    dialog.getByRole("heading", { name: "New session", exact: true }),
    dialog.getByRole("button", { name: "Close", exact: true }),
    dialog.getByTestId("new-session"),
  ])
})

test("a session row's card stays open while the pointer moves onto it, and closes when the pointer leaves", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "a phone has no hover")
  const { runtime, root } = await fixture(`hover-card-${info.project.name}`)
  await signIn(page, runtime, root)
  const row = page.getByTestId("session-row").first()
  const box = (await row.boundingBox())!
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2)
  const card = page.locator("[data-slot='hover-card-content']")
  await expect(card).toBeVisible()
  const inside = (await card.boundingBox())!
  await page.mouse.move(inside.x + inside.width / 2, inside.y + inside.height / 2, { steps: POINTER_STEPS })
  await expect(card).toBeVisible()
  await page.mouse.move(inside.x + inside.width + LEAVE_PX, inside.y + inside.height / 2, { steps: POINTER_STEPS })
  await expect(card).toHaveCount(0)
})
