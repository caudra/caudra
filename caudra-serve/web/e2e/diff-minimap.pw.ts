import { test, expect, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

const FILE = "long.txt"
const LINES = Array.from({ length: 300 }, (_, index) => `plain line ${index + 1} of the minimap fixture`)
const REMOVED = { from: 150, to: 190 }
const ADDED = Array.from({ length: 30 }, (_, index) => `added line ${index + 1} of the minimap fixture`)
const AFTER = [...LINES.slice(0, REMOVED.from), ...LINES.slice(REMOVED.to, 250), ...ADDED, ...LINES.slice(250)]
/** How far one channel must outweigh the others for a pixel to read as a band's color. */
const TINT = 40
/** The browser's report of a failed request, such as the ones before signing in. */
const RESOURCE_ERROR = "Failed to load resource"
const exec = promisify(execFile)

async function openSession(page: Page, name: string, files: (root: string, git: (...args: string[]) => Promise<string>) => Promise<void>) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, name)
  const git = async (...args: string[]) => (await exec("git", args, { cwd: root, env: runtime.env })).stdout.trim()
  await mkdir(root, { recursive: true })
  await git("init", "-b", name)
  await files(root, git)
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  page.on("console", message => { if (message.type() === "error" && !message.text().startsWith(RESOURCE_ERROR)) errors.push(message.text()) })
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  if (!await page.getByTestId("cwd").isVisible()) await page.getByText("Advanced directory", { exact: true }).click()
  await page.getByTestId("cwd").fill(root)
  await page.getByTestId("new-session").click()
  await expect(page.getByTestId("prompt")).toBeVisible()
  await page.waitForURL(/\/sessions\/[^/?]+/)
  return { session: new URL(page.url()).pathname, errors }
}

/** Whether the minimap's canvas has pixels tinted red, as removed lines are, and green, as added ones are. */
const tints = (minimap: Locator) => minimap.locator("canvas").evaluate((canvas: HTMLCanvasElement, tint) => {
  const { data } = canvas.getContext("2d")!.getImageData(0, 0, canvas.width, canvas.height)
  let red = false
  let green = false
  for (let index = 0; index < data.length; index += 4) {
    if (!data[index + 3]) continue
    const [r, g, b] = [data[index], data[index + 1], data[index + 2]]
    red ||= r > g + tint && r > b + tint
    green ||= g > r + tint && g > b + tint
  }
  return { red, green }
}, TINT)

test("diffs show a minimap that scrolls them, in both layouts, behind the editors' toggle", async ({ page }, info) => {
  const { session, errors } = await openSession(page, `diff-minimap-${info.project.name}`, async (root, git) => {
    await git("config", "user.name", "Minimap test")
    await git("config", "user.email", "minimap@example.invalid")
    await git("config", "commit.gpgsign", "false")
    await writeFile(join(root, FILE), `${LINES.join("\n")}\n`)
    await git("add", ".")
    await git("commit", "-m", "test: minimap fixture")
    await writeFile(join(root, FILE), `${AFTER.join("\n")}\n`)
  })
  await page.goto(`${session}?diff=${FILE}`)
  const diff = page.getByRole("region", { name: `Diff for ${FILE}`, exact: true }).filter({ visible: true })
  await expect(diff).toContainText("added line 1 of")
  const minimap = diff.locator(".cm-minimap")
  if (info.project.name !== "desktop") {
    await expect(minimap).not.toBeVisible()
    expect(errors).toEqual([])
    return
  }
  const layout = page.getByRole("radiogroup", { name: "Diff layout", exact: true })
  const body = diff.locator(".dv-body")
  const scrollTop = () => body.evaluate(element => element.scrollTop)
  const maxScroll = () => body.evaluate(element => element.scrollHeight - element.clientHeight)

  await layout.getByRole("radio", { name: "Unified", exact: true }).click()
  await expect(diff).toHaveAttribute("data-layout", "unified")
  await expect(minimap).toBeVisible()
  await expect.poll(() => tints(minimap)).toEqual({ red: true, green: true })
  const map = (await minimap.boundingBox())!
  await minimap.click({ position: { x: map.width / 2, y: map.height - 4 } })
  await expect.poll(async () => await scrollTop() > await maxScroll() / 2).toBe(true)
  const slider = (await minimap.locator(".cm-minimap-slider").boundingBox())!
  await page.mouse.move(slider.x + slider.width / 2, slider.y + slider.height / 2)
  await page.mouse.down()
  await page.mouse.move(slider.x + slider.width / 2, map.y - slider.height, { steps: 5 })
  await page.mouse.up()
  await expect.poll(scrollTop).toBe(0)
  await page.mouse.move(map.x + map.width / 2, map.y + map.height / 2)
  await page.mouse.wheel(0, map.height)
  await expect.poll(scrollTop).toBeGreaterThan(0)
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, "diff-minimap-unified.png"), animations: "disabled" })

  await layout.getByRole("radio", { name: "Split", exact: true }).click()
  await expect(diff).toHaveAttribute("data-layout", "split")
  await expect(minimap).toBeVisible()
  await expect.poll(() => tints(minimap)).toEqual({ red: true, green: true })
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, "diff-minimap-split.png"), animations: "disabled" })
  await page.emulateMedia({ colorScheme: "dark" })
  await expect.poll(() => tints(minimap)).toEqual({ red: true, green: true })
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, "diff-minimap-split-dark.png"), animations: "disabled" })
  await page.emulateMedia({ colorScheme: "light" })

  const toggle = diff.getByRole("button", { name: "Minimap", exact: true })
  await expect(toggle).toHaveAttribute("aria-pressed", "true")
  await toggle.click()
  await expect(toggle).toHaveAttribute("aria-pressed", "false")
  await expect(minimap).toHaveCount(0)
  await page.goto(`${session}?file=${FILE}`)
  const editor = page.locator(".cm-editor", { has: page.getByRole("textbox", { name: `Editor for ${FILE}`, exact: true }) })
  await expect(editor).toBeVisible()
  await expect(editor.locator(".cm-minimap")).toHaveCount(0)
  await page.getByRole("button", { name: "Tab actions", exact: true }).click()
  await page.getByRole("menuitemcheckbox", { name: "Minimap", exact: true }).click()
  await expect(editor.locator(".cm-minimap")).toBeVisible()
  expect(errors).toEqual([])
})
