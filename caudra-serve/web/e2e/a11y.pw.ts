import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { PHONE_LAYOUT_PX } from "../src/lib/breakpoints"
import { ALL_TABS } from "../src/lib/menu-labels"
import { SMOKE_PROMPT, SMOKE_REPLY } from "./model"

const exec = promisify(execFile)
const TAB_LIMIT = 400
const REDUCED_MOTION_MS = 1
const MIN_TOUCH_TARGET = 44
const DESKTOP_STOPS = ["Toggle Sidebar", "Search everything", "New session", "Open right panel", "Search sessions", "Settings", "Resize sidebar", "New tab", "Tab actions", "Controls", "Session menu", "Message", "Attach images"]
const PHONE_STOPS = ["Toggle Sidebar", `${ALL_TABS}, 1`, "Menu", "Session menu", "Message", "Attach images", "Tabs", "Files", "Changes", "Tasks"]

type CspWindow = Window & { violations: string[] }

async function signIn(page: Page) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  if (!await page.getByTestId("cwd").isVisible()) await page.getByText("Advanced directory", { exact: true }).click()
  await page.getByTestId("cwd").fill(runtime.project)
  await page.getByTestId("new-session").click()
  await expect(page.getByTestId("prompt")).toBeVisible()
}

const focused = (page: Page) => page.evaluate(() => {
  const element = document.activeElement as HTMLElement | null
  if (!element || element === document.body) return null
  const style = getComputedStyle(element)
  const box = element.getBoundingClientRect()
  const outlined = style.outlineStyle !== "none" && parseFloat(style.outlineWidth) > 0
  return {
    label: element.getAttribute("aria-label") || element.innerText?.trim().slice(0, 40) || element.getAttribute("placeholder") || element.tagName,
    role: element.getAttribute("role") ?? element.tagName.toLowerCase(),
    visible: outlined || style.boxShadow !== "none",
    onScreen: box.width > 0 && box.height > 0 && box.right > 0 && box.left < innerWidth,
    html: element.outerHTML.slice(0, 120),
  }
})

test("keyboard reaches every region with a visible focus, focus returns, motion reduces, and the app installs", async ({ page }, info) => {
  const phone = page.viewportSize()!.width < PHONE_LAYOUT_PX
  await page.addInitScript(() => {
    (window as unknown as CspWindow).violations = []
    document.addEventListener("securitypolicyviolation", (event) => (window as unknown as CspWindow).violations.push(`${event.violatedDirective} ${event.blockedURI}`))
  })
  await signIn(page)
  await page.getByTestId("prompt").fill(SMOKE_PROMPT)
  await page.getByTestId("send").click()
  await expect(page.getByText(SMOKE_REPLY, { exact: true })).toBeVisible({ timeout: 40_000 })
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
  await page.locator("body").click({ position: { x: 1, y: 1 } })
  const stops: NonNullable<Awaited<ReturnType<typeof focused>>>[] = []
  for (let step = 0; step < TAB_LIMIT; step++) {
    await page.keyboard.press("Tab")
    const stop = await focused(page)
    if (stop && stops.length > 0 && stop.html === stops[0].html && stop.label === stops[0].label) break
    if (stop) stops.push(stop)
  }
  await writeFile(join(process.env.E2E_ARTIFACTS!, `${info.project.name}-tab-order.json`), JSON.stringify(stops, null, 2))
  expect(stops.filter((stop) => !stop.visible || !stop.onScreen)).toEqual([])
  const labels = new Set(stops.map((stop) => stop.label))
  for (const label of phone ? PHONE_STOPS : DESKTOP_STOPS) expect(labels, label).toContain(label)
  const call = page.getByTestId("tool-card").first()
  const rowDetails = call.locator(".tool-header").first().getByTestId("row-details")
  expect(labels).toContain(await rowDetails.getAttribute("aria-label"))
  if (info.project.use.hasTouch === true) {
    const box = (await rowDetails.boundingBox())!
    expect(Math.min(box.width, box.height)).toBeGreaterThanOrEqual(MIN_TOUCH_TARGET)
  }
  await call.locator(".tool-toggle").first().focus()
  await page.keyboard.press("Shift+F10")
  const callDetails = page.getByRole("menu", { name: "Row actions" })
  await expect(callDetails).toBeVisible()
  await expect(callDetails).toHaveAttribute("data-testid", "row-details-panel")
  await page.keyboard.press("Escape")
  await expect(callDetails).toBeHidden()
  await expect(rowDetails).toBeFocused()
  await expect(page.getByRole("log", { name: "Conversation" })).toHaveAttribute("aria-live", "off")
  await expect(page.getByTestId("turn-announcement")).toContainText(SMOKE_REPLY)

  const prompt = page.getByTestId("prompt")
  await prompt.focus()
  await page.keyboard.press("Control+k")
  await expect(page.getByRole("dialog", { name: "Go to anything" })).toBeVisible()
  await page.keyboard.press("Escape")
  await expect(prompt).toBeFocused()
  const trigger = page.getByRole("button", { name: phone ? "Toggle Sidebar" : "New session", exact: true })
  const sheet = page.getByRole("dialog", { name: phone ? "Sidebar" : "New session" })
  await page.emulateMedia({ reducedMotion: "reduce" })
  await trigger.focus()
  await page.keyboard.press("Enter")
  await expect(sheet).toBeVisible()
  const durations = await page.evaluate(() => document.getAnimations().map((animation) => Number(animation.effect?.getComputedTiming().duration ?? 0)))
  expect(durations.filter((duration) => duration > REDUCED_MOTION_MS)).toEqual([])
  await page.keyboard.press("Escape")
  await expect(sheet).toBeHidden()
  await expect(trigger).toBeFocused()

  const manifestHref = await page.locator('link[rel="manifest"]').getAttribute("href")
  const manifest = await (await page.request.get(manifestHref!)).json()
  expect(manifest).toMatchObject({ name: "Caudra", short_name: "Caudra", start_url: "/", display: "standalone", display_override: ["fullscreen", "standalone"] })
  expect(manifest.icons.map((icon: { sizes: string; purpose?: string }) => `${icon.sizes} ${icon.purpose ?? "any"}`)).toEqual(expect.arrayContaining(["192x192 any", "512x512 any", "512x512 maskable"]))
  for (const icon of [...manifest.icons, { src: "/favicon.ico" }, { src: "/apple-touch-icon.png" }]) {
    const response = await page.request.get(icon.src)
    expect(response.ok(), icon.src).toBe(true)
    expect(response.headers()["content-type"], icon.src).toMatch(/^image\//)
  }
  await expect(page.locator('meta[name="theme-color"]')).toHaveCount(2)
  expect(await page.evaluate(() => (window as unknown as CspWindow).violations)).toEqual([])
})
