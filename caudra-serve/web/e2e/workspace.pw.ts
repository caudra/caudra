import { test, expect } from "@playwright/test"
import { execFile } from "node:child_process"
import { promisify } from "node:util"
import { readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"

import { SIDEBAR_RAIL_PX } from "../src/lib/layout"
import { TAB_SWITCHER } from "../src/lib/menu-labels"
import { SMOKE_PROMPT, SMOKE_REPLY } from "./model"
import { appAction } from "./menus"
import { chooseTheme, hideSidebarSheet, openSettings } from "./settings"
import { closeTabList, openNewTab, openNewTabMenu } from "./tabs"
import { sessionAfter, startSession } from "./actions"

const HOME_PATH = "/"
const AA_TEXT = 4.5
const AA_NON_TEXT = 3
const TEXT_PAIRS = [
  ["--foreground", "--background"],
  ["--muted-foreground", "--background"],
  ["--muted-foreground", "--muted"],
  ["--muted-foreground", "--accent"],
  ["--muted-foreground", "--card"],
  ["--muted-foreground", "--popover"],
  ["--destructive", "--background"],
  ["--destructive", "--muted"],
  ["--primary-foreground", "--primary"],
  ["--secondary-foreground", "--secondary"],
  ["--accent-foreground", "--accent"],
  ["--card-foreground", "--card"],
  ["--popover-foreground", "--popover"],
  ["--sidebar-foreground", "--sidebar"],
  ["--sidebar-accent-foreground", "--sidebar-accent"],
]
const FOCUS_PAIRS = [["--ring", "--background"], ["--ring", "--muted"], ["--sidebar-ring", "--sidebar"]]

test("sign in, chat, navigate panels, and restore a deep link", async ({ page }, info) => {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const network: string[] = []
  const external: string[] = []
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  page.on("websocket", (socket) => {
    const url = new URL(socket.url())
    network.push(url.pathname)
    if (`http://${url.host}` !== runtime.origin) external.push(url.origin)
  })
  page.on("console", (message) => { if (message.type() === "error" && message.text().includes("Content Security Policy")) errors.push(message.text()) })
  await page.route("**/*", async (route) => {
    const url = new URL(route.request().url())
    network.push(url.pathname)
    if (url.origin !== runtime.origin) { external.push(url.origin); await route.abort(); return }
    await route.continue()
  })
  await page.goto("/")
  await expect(page.getByTestId("sign-in")).toBeVisible()
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  const link = stdout.match(/http:\/\/127\.0\.0\.1:\d+\/(#code=[A-Za-z0-9_-]+)/)
  expect(link).not.toBeNull()
  await page.goto(`/${link![1]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  await expect(page).not.toHaveURL(/code=/)
  await startSession(page, runtime.project)
  await expect(page).toHaveURL(/\/sessions\/[^/?]+/)
  await page.getByTestId("prompt").fill(SMOKE_PROMPT)
  await page.getByTestId("send").click()
  await expect(page.getByText(SMOKE_REPLY, { exact: true })).toBeVisible({ timeout: 40_000 })
  await expect(page.getByTestId("work-group")).toBeVisible()
  await page.getByTestId("work-group").getByRole("button").first().click()
  await expect(page.getByTestId("tool-card")).toBeVisible()
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
  const phone = info.project.name === "phone"
  if (phone) {
    await expect(page.getByRole("navigation", { name: "Workspace", exact: true })).toBeVisible()
    await page.getByRole("button", { name: "Toggle Sidebar" }).click()
    await expect(page.getByRole("dialog", { name: "Sidebar" })).toBeVisible()
    await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, "phone-sidebar.png"), animations: "disabled" })
    await page.keyboard.press("Escape")
    await page.getByRole("navigation", { name: "Workspace", exact: true }).getByRole("button", { name: "Files", exact: true }).click()
  } else {
    await page.getByRole("button", { name: "Open right panel" }).click()
  }
  const tabs = page.getByRole("navigation", { name: phone ? "Workspace" : "Right panel", exact: true })
  for (const label of ["Files", "Changes"]) {
    await tabs.getByRole("button", { name: label, exact: true }).click()
    await expect(page.getByTestId("workbench-unavailable")).toContainText("This session runs outside a Git worktree")
    await expect(page.getByTestId("workbench-unavailable").getByTestId("worktree-choice")).toBeVisible()
  }
  if (phone) {
    await expect(tabs.getByRole("button", { name: "Changes", exact: true })).toHaveAttribute("aria-current", "page")
    await expect(page.getByRole("heading", { name: "Changes", exact: true }), "the bottom bar names the panel, so it needs no heading").toHaveCount(0)
    await expect(page.getByRole("button", { name: "Close panel", exact: true })).toHaveCount(0)
    await expect(page.getByRole("button", { name: "Help with Changes", exact: true })).toBeVisible()
    await page.goto(`${new URL(page.url()).pathname}?panel=preview`)
  } else await tabs.getByRole("button", { name: "Preview", exact: true }).click()
  await expect(page.getByText("Open media from the conversation to preview it here.")).toBeVisible()
  await page.getByRole("button", { name: "Close panel", exact: true }).click()
  await page.getByRole("button", { name: "Undo", exact: true }).click()
  await expect(page.getByText("Open media from the conversation to preview it here.")).toBeVisible()
  if (phone) await tabs.getByRole("button", { name: "Tabs", exact: true }).click()
  const newTabEntry = page.getByRole("button", { name: "New tab", exact: true }).or(page.getByTestId(TAB_SWITCHER)).filter({ visible: true })
  await openNewTabMenu(page)
  await expect(page.getByTestId("new-terminal")).toBeVisible()
  await expect(page.getByTestId("new-browser-tab")).toBeEnabled()
  await page.keyboard.press("Escape")
  await expect(page.getByRole("menu")).toHaveCount(0)
  await closeTabList(page)
  let rightWidth: number | undefined
  if (!phone) {
    const right = page.locator('#right[data-panel]')
    const before = (await right.boundingBox())!.width
    const separator = page.getByRole("separator", { name: "Resize right panel" })
    await separator.focus()
    await separator.press("ArrowLeft")
    await expect.poll(async () => (await right.boundingBox())!.width).toBeGreaterThan(before)
    rightWidth = (await right.boundingBox())!.width
  }
  const deepLink = page.url()
  await page.reload()
  await expect(newTabEntry).toBeVisible()
  await expect(page).toHaveURL(deepLink)
  if (rightWidth !== undefined) {
    await expect.poll(async () => Math.abs((await page.locator('#right[data-panel]').boundingBox())!.width - rightWidth!)).toBeLessThan(2)
  }
  await openNewTab(page, "new-terminal")
  const terminalInput = page.locator(".xterm-helper-textarea")
  if (phone) {
    await expect(page.getByTestId("terminal-screen")).toBeVisible()
    await expect(terminalInput).not.toBeFocused()
    await page.getByTestId("terminal-keyboard").tap()
  }
  await expect(terminalInput).toBeFocused()
  await terminalInput.press("Control+b")
  await terminalInput.press("Control+n")
  await expect(page).toHaveURL(deepLink)
  await expect(page.getByRole("dialog", { name: "Sidebar" })).not.toBeVisible()
  if (!phone) expect((await page.locator('#sidebar[data-panel]').boundingBox())!.width).toBeGreaterThan(SIDEBAR_RAIL_PX)
  await page.getByTestId("close-terminal").click()
  await expect(page.getByTestId("terminal-screen")).not.toBeVisible()
  if (phone) await page.getByRole("navigation", { name: "Workspace", exact: true }).getByRole("button", { name: "Tabs", exact: true }).click()
  await expect(page.getByText(SMOKE_REPLY, { exact: true })).toBeVisible()
  await chooseTheme(page, "Dark")
  await expect(page.locator("html")).toHaveClass("dark")
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}.png`), animations: "disabled" })
  await page.getByTestId("prompt").focus()
  await page.keyboard.type("?")
  await page.keyboard.press("Control+n")
  await expect(page.getByTestId("prompt")).toHaveValue("?")
  await expect(page.getByRole("dialog", { name: "Keyboard shortcuts" })).not.toBeVisible()
  await openSettings(page)
  await page.getByRole("menuitem", { name: /^Keyboard shortcuts/ }).click()
  await expect(page.getByRole("dialog", { name: "Keyboard shortcuts" })).toBeVisible()
  await page.keyboard.press("Escape")
  await expect(page.getByRole("button", { name: "Settings", exact: true })).toBeFocused()
  await hideSidebarSheet(page)
  await page.getByTestId("prompt").fill("")
  await expect(page.getByRole("dialog")).toHaveCount(0)
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur())
  await page.keyboard.press("?")
  await expect(page.getByRole("dialog", { name: "Keyboard shortcuts" })).toBeVisible()
  await page.keyboard.press("Escape")
  if (phone) {
    const targets = await page.getByRole("navigation", { name: "Workspace", exact: true }).getByRole("button").all()
    for (const target of targets) {
      const size = (await target.boundingBox())!
      expect(size.width).toBeGreaterThanOrEqual(44)
      expect(size.height).toBeGreaterThanOrEqual(44)
    }
    await page.setViewportSize({ width: 390, height: 500 })
    await page.getByTestId("prompt").focus()
    const composer = (await page.getByTestId("prompt").boundingBox())!
    expect(composer.y + composer.height).toBeLessThan(500)
  }
  const firstSession = new URL(page.url()).pathname
  await expect(page.getByRole("dialog")).toHaveCount(0)
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur())
  await page.keyboard.press("Control+n")
  await expect(page.getByRole("dialog", { name: "New", exact: true }).getByTestId("new-chat")).toHaveAttribute("aria-selected", "true")
  await page.keyboard.press("Escape")
  await appAction(page, "New session")
  await page.getByTestId("new-session-flow").filter({ visible: true }).getByTestId("new-session").click()
  const secondSession = await sessionAfter(page, firstSession)
  const path = () => new URL(page.url()).pathname
  /** Steps through history past the New session tab the second session took over. */
  const step = async (move: () => Promise<unknown>, to: string) => {
    await move()
    await expect.poll(path).toBe(HOME_PATH)
    await move()
    await expect.poll(path).toBe(to)
  }
  await step(() => page.goBack(), firstSession)
  await expect(page.getByText(SMOKE_REPLY, { exact: true })).toBeVisible()
  await step(() => page.goForward(), secondSession)
  await expect(page.getByText(SMOKE_REPLY, { exact: true })).not.toBeVisible()
  await step(() => page.goBack(), firstSession)
  await expect(page.getByText(SMOKE_REPLY, { exact: true })).toBeVisible()
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true)
  await writeFile(join(process.env.E2E_ARTIFACTS!, `${info.project.name}-network.json`), JSON.stringify({ network, external, errors }, null, 2))
  expect(external).toEqual([])
  expect(errors).toEqual([])
})

test("theme applies before the app loads and text colors meet AA contrast", async ({ page }) => {
  await page.goto("/")
  const colors: { theme: string; contrast: number; focus: number }[] = []
  for (const theme of ["light", "dark"]) {
    await page.evaluate((theme) => localStorage.setItem("caudra-theme", theme), theme)
    await page.route(/\/assets\/.*\.js$/, (route) => route.abort())
    await page.reload()
    await expect(page.locator("html")).toHaveClass(theme === "dark" ? "dark" : "")
    const contrast = await page.evaluate(({ TEXT_PAIRS, FOCUS_PAIRS }) => {
      const canvas = document.createElement("canvas")
      const context = canvas.getContext("2d")!
      const styles = getComputedStyle(document.documentElement)
      const luminance = (token: string) => {
        context.fillStyle = styles.getPropertyValue(token).trim()
        context.fillRect(0, 0, 1, 1)
        const rgb = [...context.getImageData(0, 0, 1, 1).data].slice(0, 3).map((channel) => {
          const value = channel / 255
          return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4
        })
        return rgb[0] * 0.2126 + rgb[1] * 0.7152 + rgb[2] * 0.0722
      }
      const ratio = ([fg, bg]: string[]) => {
        const a = luminance(fg)
        const b = luminance(bg)
        return (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05)
      }
      return {
        text: Math.min(...TEXT_PAIRS.map(ratio)),
        focus: Math.min(...FOCUS_PAIRS.map(ratio)),
      }
    }, { TEXT_PAIRS, FOCUS_PAIRS })
    colors.push({ theme, contrast: contrast.text, focus: contrast.focus })
    expect(contrast.text).toBeGreaterThanOrEqual(AA_TEXT)
    expect(contrast.focus).toBeGreaterThanOrEqual(AA_NON_TEXT)
    await page.unroute(/\/assets\/.*\.js$/)
  }
  await writeFile(join(process.env.E2E_ARTIFACTS!, "contrast.json"), JSON.stringify(colors, null, 2))
})
