import { expect, test, type Page, type TestInfo } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { ARTIFACTS_AUTO_OPEN_KEY } from "../src/media/auto-open-setting"
import { saveToProject, startSession } from "./actions"
import { revealEarlier, shoot } from "./timeline"
import { ARTIFACTS_LIVE_SECONDS, ARTIFACTS_PROMPT, ARTIFACTS_REPLY, ARTIFACTS_TITLE, artifactPage, README_PROMPT, README_REPLY, SCROLL_VISUALS, VISUALS_PROMPT, VISUALS_REPLY, VISUAL_SVG } from "./model"

const exec = promisify(execFile)
const SAVED = "dashboard.html"
const LIVE_MS = ARTIFACTS_LIVE_SECONDS * 1000
const EXPECT_TIMEOUT_MS = 15_000
const TEST_TIMEOUT_MS = 60_000 + LIVE_MS
const SHOTS = "artifacts"
const LAST_CODE_CARD = '[data-testid="tool-card"][data-tool="code"]:not([data-nested])'

async function openSession(page: Page, name: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, name)
  await mkdir(root)
  await exec("git", ["init", "-b", "artifacts"], { cwd: root, env: runtime.env })
  await page.addInitScript((key) => { if (window === top) localStorage.setItem(key, "on") }, ARTIFACTS_AUTO_OPEN_KEY)
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, root)
  return root
}

/** Opens the Artifacts panel from its tab, or from the bottom bar on a phone. */
async function openArtifacts(page: Page, info: TestInfo) {
  const phone = info.project.name === "phone"
  if (!phone) await page.getByRole("button", { name: /^Open right panel/ }).click()
  await page.getByRole("navigation", { name: phone ? "Workspace" : "Right panel", exact: true }).getByRole("button", { name: /^Artifacts/ }).click()
}

test("scrolling away and back keeps a recent inline table and its filter", async ({ page }, info) => {
  test.setTimeout(TEST_TIMEOUT_MS)
  await openSession(page, `scroll-${info.project.name}`)
  await page.getByTestId("prompt").fill(SCROLL_VISUALS)
  await page.getByTestId("send").click()
  await expect(page.getByText(VISUALS_REPLY, { exact: true })).toBeVisible({ timeout: EXPECT_TIMEOUT_MS })
  await page.reload()
  const last = page.locator('iframe[title="Measurements 12"]')
  const search = last.contentFrame().getByRole("searchbox")
  await search.fill("100")
  const url = await last.getAttribute("src")
  const list = page.getByTestId("message-list")
  await list.dispatchEvent("wheel", { deltaY: -1 })
  await list.evaluate(el => el.scrollTo(0, 0))
  await expect(page.locator('iframe[title="Measurements 1"]').contentFrame().getByRole("searchbox")).toBeVisible()
  await expect(last).not.toBeInViewport()
  await list.evaluate(el => el.scrollTo(0, el.scrollHeight))
  await expect(last).toBeInViewport()
  await expect(last).toHaveAttribute("src", url!)
  await expect(search).toHaveValue("100")

  for (let run = 11; run >= 2; run--) {
    const table = page.locator(`iframe[title="Measurements ${run}"]`)
    await revealEarlier(page, table)
    await table.scrollIntoViewIfNeeded()
    await expect(table).toBeInViewport()
  }
  await expect(last).not.toBeAttached()
})

test("inline charts, tables and standalone SVGs survive replay without opening Artifacts", async ({ page }, info) => {
  test.setTimeout(TEST_TIMEOUT_MS)
  await page.emulateMedia({ colorScheme: null })
  await page.addInitScript(() => { if (window === top) localStorage.setItem("caudra-theme", "dark") })
  const root = await openSession(page, `visuals-${info.project.name}`)
  await page.getByTestId("prompt").fill(VISUALS_PROMPT)
  await page.getByTestId("send").click()
  const reply = page.getByText(VISUALS_REPLY, { exact: true })
  await expect(reply).toBeVisible({ timeout: EXPECT_TIMEOUT_MS })
  const cards = page.getByTestId("inline-visual")
  const panel = page.getByTestId("media-panel")
  await expect(panel).toHaveCount(0)
  await expect(cards).toHaveCount(3)
  const first = cards.filter({ hasText: "Timing" })
  await revealEarlier(page, first)
  await first.scrollIntoViewIfNeeded()
  const chart = first.locator("iframe")
  if (info.project.name === "phone") await first.getByText("Tap to interact").tap()
  await chart.contentFrame().getByRole("button", { name: /view as table/i }).click()
  await expect(chart.contentFrame().getByRole("table")).toBeVisible()
  const measurements = cards.filter({ hasText: "Measurements" })
  if (info.project.name === "phone") await measurements.getByText("Tap to interact").tap()
  const table = measurements.locator("iframe").contentFrame()
  await table.getByRole("button", { name: "ms" }).click()
  await expect(table.locator("tbody")).toContainText("second")
  await table.getByRole("searchbox").fill("first")
  await expect(table.locator("tbody")).toContainText("first")

  await page.reload()
  await expect(reply).toBeVisible()
  await expect(cards).toHaveCount(3)
  await expect(panel).toHaveCount(0)
  const card = cards.last()
  await card.scrollIntoViewIfNeeded()
  const frame = card.locator("iframe")
  await expect(frame).toHaveAttribute("sandbox", "")
  await expect(frame).toHaveAttribute("src", /svg-frame\?/)
  await expect(frame.contentFrame().locator("rect").first()).toHaveCSS("fill", "rgb(138, 180, 248)")
  const rect = await frame.boundingBox()
  expect(rect!.width / rect!.height).toBeCloseTo(4, 1)
  await card.getByRole("button", { name: "Zoom in" }).click()
  await expect.poll(async () => (await frame.boundingBox())!.width).toBeGreaterThan(rect!.width)
  const download = page.waitForEvent("download")
  await card.getByRole("button", { name: /download/i }).click()
  const saved = await download
  expect(saved.suggestedFilename()).toMatch(/\.svg$/)
  expect(await readFile(await saved.path(), "utf8")).toBe(VISUAL_SVG)
  await card.getByRole("button", { name: "Expand" }).click()
  await expect(panel.locator("iframe")).toHaveAttribute("sandbox", "")
  await saveToProject(panel)
  const dialog = page.getByTestId("save-as")
  const file = dialog.getByRole("textbox", { name: "File name" })
  await expect(file).toHaveValue("Stages.svg")
  await dialog.getByRole("button", { name: "Save", exact: true }).click()
  await expect(dialog).toHaveCount(0)
  expect(await readFile(join(root, "Stages.svg"), "utf8")).toBe(VISUAL_SVG)
})

test("a page the agent renders opens in Artifacts beside the chat, versioned and saved to the project", async ({ page }, info) => {
  test.setTimeout(TEST_TIMEOUT_MS)
  const root = await openSession(page, `artifacts-${info.project.name}`)
  await page.getByTestId("prompt").fill(ARTIFACTS_PROMPT)
  await page.getByTestId("send").click()
  const panel = page.getByTestId("media-panel")
  const phone = info.project.name === "phone"
  if (!phone) {
    await expect(panel.locator("iframe").contentFrame().locator("#version")).toHaveText("Dashboard version 2", { timeout: LIVE_MS })
    expect(await page.locator(LAST_CODE_CARD).last().getAttribute("data-status"), "the page opens while the snippet that rendered it still runs").toBe("running")
  }
  await expect(page.getByText(ARTIFACTS_REPLY, { exact: true })).toBeVisible({ timeout: LIVE_MS + EXPECT_TIMEOUT_MS })
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")

  if (phone) {
    await expect(panel).toHaveCount(0)
    expect(page.url()).not.toMatch(/panel=preview/)
    return
  }
  await expect.poll(() => Object.fromEntries(new URL(page.url()).searchParams)).toMatchObject({ panel: "preview", artifact: `page:${ARTIFACTS_TITLE}` })
  await expect(panel.locator("iframe").contentFrame().locator("#version")).toHaveText("Dashboard version 2")
  const version = panel.getByRole("combobox", { name: "Version" })
  await expect(version).toHaveValue("1")
  await version.selectOption({ label: "Version 1" })
  await expect(panel.locator("iframe").contentFrame().locator("#version")).toHaveText("Dashboard version 1")
  await panel.getByRole("button", { name: "Show latest", exact: true }).click()
  await expect(panel.locator("iframe").contentFrame().locator("#version")).toHaveText("Dashboard version 2")

  await saveToProject(panel)
  const dialog = page.getByTestId("save-as")
  await expect(dialog.getByRole("textbox", { name: "File name" })).toHaveValue(`${ARTIFACTS_TITLE}.html`)
  await dialog.getByRole("textbox", { name: "File name" }).fill(SAVED)
  await dialog.getByRole("button", { name: "Save", exact: true }).click()
  await expect(dialog).toHaveCount(0)
  expect(await readFile(join(root, SAVED), "utf8"), "the stored page, with the policy render.html gave it").toContain(artifactPage(2))

  await version.selectOption({ label: "Version 1" })
  await saveToProject(panel)
  await dialog.getByRole("textbox", { name: "File name" }).fill(SAVED)
  await dialog.getByRole("button", { name: "Save", exact: true }).click()
  await dialog.getByRole("button", { name: "Replace", exact: true }).click()
  await expect(dialog).toHaveCount(0)
  expect(await readFile(join(root, SAVED), "utf8")).toContain(artifactPage(1))

  await page.getByRole("button", { name: "Close panel", exact: true }).click()
  await page.reload()
  await expect(page.getByText(ARTIFACTS_REPLY, { exact: true })).toBeVisible()
  await expect(page.getByTestId("media-panel"), "a replayed page leaves the panel closed").toHaveCount(0)
})

test("the gallery shows what the agent made, and fullscreen turns through it with the arrow keys", async ({ page }, info) => {
  test.setTimeout(TEST_TIMEOUT_MS)
  await openSession(page, `gallery-${info.project.name}`)
  await page.getByTestId("prompt").fill(VISUALS_PROMPT)
  await page.getByTestId("send").click()
  await expect(page.getByText(VISUALS_REPLY, { exact: true })).toBeVisible({ timeout: EXPECT_TIMEOUT_MS })
  await openArtifacts(page, info)

  const panel = page.getByTestId("media-panel")
  const gallery = panel.getByRole("list", { name: "Artifacts", exact: true })
  await expect(gallery.getByRole("button")).toHaveText([/^Stages/, /^Measurements/, /^Timing/])
  await expect(gallery.locator("iframe[data-loaded]").first()).toBeVisible()
  await shoot(page, info, SHOTS, "gallery")

  await gallery.getByRole("button", { name: /^Timing/ }).click()
  const position = panel.getByTestId("media-position")
  await expect(position).toHaveText("3 / 3")
  await shoot(page, info, SHOTS, "viewer")
  await panel.getByRole("button", { name: "Fullscreen", exact: true }).click()
  const dialog = page.getByRole("dialog")
  await expect(dialog.getByRole("heading", { name: "Timing", exact: true })).toBeVisible()
  await expect(dialog.locator("iframe").contentFrame().getByRole("button", { name: /view as table/i })).toBeVisible()
  await shoot(page, info, SHOTS, "fullscreen")
  await page.keyboard.press("ArrowLeft")
  await expect(dialog.getByRole("heading", { name: "Measurements", exact: true })).toBeVisible()
  await page.keyboard.press("Home")
  await expect(dialog.getByRole("heading", { name: "Stages", exact: true })).toBeVisible()
  await page.keyboard.press("ArrowRight")
  await expect(dialog.getByRole("heading", { name: "Measurements", exact: true })).toBeVisible()
  await page.keyboard.press("Escape")
  await expect(dialog).toHaveCount(0)
  await expect(position).toHaveText("2 / 3")

  await panel.getByRole("button", { name: "All artifacts", exact: true }).click()
  await expect(gallery.getByRole("button", { name: /^Measurements/ })).toBeFocused()
  await panel.getByRole("radio", { name: "List", exact: true }).click()
  await shoot(page, info, SHOTS, "list")
})

test("a file the agent only reads leaves Artifacts closed and stays behind the Viewed filter", async ({ page }, info) => {
  const root = await openSession(page, `viewed-${info.project.name}`)
  await writeFile(join(root, "README.md"), "# Release notes\n\nRead me first.\n")
  await page.getByTestId("prompt").fill(README_PROMPT)
  await page.getByTestId("send").click()
  await expect(page.getByText(README_REPLY, { exact: true })).toBeVisible({ timeout: EXPECT_TIMEOUT_MS })
  const panel = page.getByTestId("media-panel")
  await expect(panel).toHaveCount(0)
  await openArtifacts(page, info)
  await panel.getByRole("button", { name: "Show viewed files", exact: true }).click()
  await expect(panel.getByRole("list", { name: "Artifacts", exact: true }).getByRole("button")).toHaveText([/^README\.md/])
  await expect(panel.locator("pre")).toContainText("Read me first.")
  await shoot(page, info, SHOTS, "viewed")
})
