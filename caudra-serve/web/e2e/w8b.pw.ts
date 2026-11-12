import { expect, test, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { W8B_PROMPT, W8B_REPLY } from "./model"

const exec = promisify(execFile)
const SEARCH_TOKEN = "DeepLinkNeedle"
const WIDE_DESKTOP_PX = 1440
const DESKTOP_SIZES = [{ width: WIDE_DESKTOP_PX, height: 900 }, { width: 1024, height: 768 }]
const RIGHT_PANEL_MIN_PX = 240
const TAB_LABELS = ["Files", "Changes", "Preview", "Tasks"]

async function chartPng(page: Page, label: string, color: string) {
  const data = await page.evaluate(([label, color]) => {
    const canvas = document.createElement("canvas")
    canvas.width = 480
    canvas.height = 300
    const context = canvas.getContext("2d")!
    context.fillStyle = color
    context.fillRect(0, 0, 480, 300)
    context.fillStyle = "#ffffff"
    context.font = "bold 32px sans-serif"
    context.fillText(label, 32, 60)
    return canvas.toDataURL("image/png").split(",")[1]
  }, [label, color])
  return Buffer.from(data, "base64")
}

async function expandWork(page: Page) {
  for (const group of await page.getByTestId("work-group").all()) {
    const button = group.getByRole("button").first()
    if ((await button.getAttribute("aria-expanded")) === "false") await button.click()
  }
  for (const card of await page.getByTestId("tool-card").all()) {
    const button = card.getByRole("button").first()
    if ((await button.getAttribute("aria-expanded")) === "false") await button.click()
  }
  for (const summary of await page.locator('[data-tool="code"] details:not([open]) > summary').all()) await summary.click()
}

test("Markdown images, fullscreen HTML, a search link and the panel tabs", async ({ page, context }, info) => {
  test.setTimeout(180_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, `w8b-${info.project.name}`)
  const cwd = join(root, "docs")
  await mkdir(join(cwd, "assets"), { recursive: true })
  await exec("git", ["init", "-b", "w8b-fixtures"], { cwd: root, env: runtime.env })
  await writeFile(join(cwd, "notes.txt"), `The ${SEARCH_TOKEN} is here.\nThe ${SEARCH_TOKEN.toLowerCase()} is not.\n`)
  const errors: string[] = []
  const external: string[] = []
  const reads: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  page.on("console", (message) => {
    if (/Content Security Policy|violates.*directive/i.test(message.text())) errors.push(message.text())
  })
  context.on("request", (request) => {
    const url = new URL(request.url())
    if (url.origin !== runtime.origin) external.push(request.url())
    else if (/\/api\/n\/self\/worktrees\/[^/]+\/read$/.test(url.pathname)) reads.push(url.searchParams.get("path")!)
  })
  const screenshot = (name: string) => page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-w8b-${name}.png`), animations: "disabled" })

  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  await writeFile(join(cwd, "assets", "session chart.png"), await chartPng(page, "Session chart", "#184f46"))
  await writeFile(join(root, "parent.png"), await chartPng(page, "Parent chart", "#253952"))
  if (!(await page.getByTestId("cwd").isVisible())) await page.getByText("Advanced directory", { exact: true }).click()
  await page.getByTestId("cwd").fill(cwd)
  await page.getByTestId("new-session").click()
  await page.getByTestId("prompt").fill(W8B_PROMPT)
  await page.getByTestId("send").click()
  await expect(page.getByText(W8B_REPLY, { exact: true })).toBeVisible()
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
  const session = new URL(page.url()).pathname
  await page.reload()

  const reply = page.getByTestId("agent-message").filter({ hasText: W8B_REPLY })
  for (const name of ["Session chart", "Parent chart"]) {
    const thumbnail = reply.getByRole("button", { name: `Open image: ${name}`, exact: true })
    await thumbnail.scrollIntoViewIfNeeded()
    await expect(thumbnail.locator("canvas")).toBeVisible()
    await expect(thumbnail.locator(".media-placeholder")).toHaveCount(0)
  }
  await expect(reply.locator("img")).toHaveCount(0)
  const remote = reply.getByRole("link", { name: "Remote image: Remote chart", exact: true })
  await expect(remote).toHaveAttribute("href", "https://external.invalid/chart.png")
  expect(reads).toEqual(expect.arrayContaining(["docs/assets/session chart.png", "parent.png"]))
  await screenshot("markdown-images")
  await reply.getByRole("button", { name: "Open image: Session chart", exact: true }).click()
  const viewer = page.getByRole("dialog", { name: "Session chart", exact: true })
  await expect(viewer.getByRole("button", { name: "Download", exact: true })).toBeEnabled()
  await expect(viewer.getByRole("button", { name: "Previous image" })).toHaveCount(0)
  await viewer.getByRole("button", { name: "Zoom in", exact: true }).click()
  await expect(viewer).toContainText("125%")
  await screenshot("markdown-viewer")
  await page.keyboard.press("Escape")
  await expect(viewer).toHaveCount(0)

  await expandWork(page)
  const inline = page.getByTestId("html-preview").first()
  await inline.scrollIntoViewIfNeeded()
  const frame = inline.locator("iframe")
  await expect(frame.contentFrame().locator("#report")).toHaveText("Fullscreen report")
  await expect(frame).toHaveAttribute("sandbox", "allow-scripts")
  await expect(frame).not.toHaveAttribute("srcdoc")
  await inline.getByRole("button", { name: "Enter fullscreen", exact: true }).click()
  await expect.poll(() => page.evaluate(() => document.fullscreenElement?.className ?? "")).toContain("media-frame-box")
  const exit = inline.getByRole("button", { name: "Exit fullscreen", exact: true })
  await expect(exit).toBeVisible()
  await expect(inline.getByRole("button", { name: "Tap to interact" })).toHaveCount(0)
  const viewport = page.viewportSize()!
  expect((await frame.boundingBox())!.width).toBe(viewport.width)
  await screenshot("html-fullscreen")
  await exit.click()
  await expect.poll(() => page.evaluate(() => document.fullscreenElement)).toBeNull()
  await expect(exit).toHaveCount(0)
  await expect(frame.contentFrame().locator("#report")).toHaveText("Fullscreen report")

  await page.goto(`${session}?search=${SEARCH_TOKEN}&case=1&include=docs/**`)
  const picker = page.getByRole("dialog", { name: "Search project", exact: true })
  await expect(picker.getByRole("textbox", { name: "Search query", exact: true })).toHaveValue(SEARCH_TOKEN)
  await expect(picker.getByRole("checkbox", { name: "Match case", exact: true })).toBeChecked()
  await expect(picker.getByRole("checkbox", { name: "Regex", exact: true })).not.toBeChecked()
  await expect(picker.getByRole("textbox", { name: "Include glob", exact: true })).toHaveValue("docs/**")
  await expect(picker.getByRole("status")).toHaveText("Search complete · 1 matches")
  await expect(picker.getByRole("heading", { name: "docs/notes.txt", exact: true })).toBeVisible()
  await expect(page).not.toHaveURL(/search=/)
  await screenshot("search-link")
  await picker.getByRole("button", { name: new RegExp(`${SEARCH_TOKEN} is here`) }).click()
  await expect(picker).toHaveCount(0)
  await expect(page.getByTestId("file-tab").filter({ hasText: "notes.txt" })).toHaveAttribute("aria-selected", "true")
  await expect(page.getByRole("textbox", { name: "Editor for docs/notes.txt", exact: true })).toContainText(SEARCH_TOKEN)

  if (info.project.name === "desktop") {
    const tabs = page.getByRole("navigation", { name: "Right panel", exact: true })
    for (const size of DESKTOP_SIZES) {
      await page.setViewportSize(size)
      await page.goto(`${session}?panel=files`)
      const panel = (await page.getByRole("region", { name: "Workspace panel", exact: true }).boundingBox())!
      for (const label of [...TAB_LABELS, "Close panel"]) {
        const target = label === "Close panel" ? page.getByRole("button", { name: label, exact: true }) : tabs.getByRole("button", { name: label, exact: true })
        const bounds = (await target.boundingBox())!
        expect(bounds.x).toBeGreaterThanOrEqual(panel.x)
        expect(bounds.x + bounds.width).toBeLessThanOrEqual(panel.x + panel.width + 0.5)
      }
      expect(await tabs.evaluate((element) => element.scrollWidth <= element.clientWidth)).toBe(true)
      for (const label of TAB_LABELS) {
        const tab = tabs.getByRole("button", { name: label, exact: true })
        await expect(tab.getByText(label, { exact: true })).toBeVisible()
        if (size.width === WIDE_DESKTOP_PX) await expect(tab.locator("svg")).toBeVisible()
      }
      await screenshot(`tabs-${size.width}`)
    }
    const right = page.locator('#right[data-panel]')
    const separator = page.getByRole("separator", { name: "Resize right panel" })
    await separator.focus()
    for (let width = (await right.boundingBox())!.width; width > RIGHT_PANEL_MIN_PX + 1; width = (await right.boundingBox())!.width) {
      await separator.press("ArrowRight")
      await expect.poll(async () => (await right.boundingBox())!.width).toBeLessThan(width)
    }
    for (const label of TAB_LABELS) {
      const tab = tabs.getByRole("button", { name: label, exact: true })
      await expect(tab.getByText(label, { exact: true })).toBeHidden()
      await expect(tab.locator("svg")).toBeVisible()
    }
    await tabs.getByRole("button", { name: "Preview", exact: true }).hover()
    await expect(page.getByRole("tooltip", { name: "Preview" })).toBeVisible()
    await screenshot("tabs-narrow")
  } else {
    await page.goto(`${session}?panel=files`)
    await expect(page.getByRole("navigation", { name: "Workspace", exact: true }).getByRole("button", { name: "Files", exact: true })).toBeVisible()
    await screenshot("tabs-phone")
  }
  expect(errors).toEqual([])
  expect(external).toEqual([])
})
