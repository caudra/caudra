import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

const TITLE = "osc title"
const COPIED = "copied by a program"
const COLOURED = "truecolour"
const RED = [255, 0, 0]
const BLUE = [0, 0, 255]

async function signIn(page: Page) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  if (!await page.getByTestId("cwd").isVisible()) await page.getByText("Advanced directory", { exact: true }).click()
  await page.getByTestId("cwd").fill(runtime.project)
  await page.getByTestId("new-session").click()
  await expect(page.getByTestId("prompt")).toBeVisible()
}

async function openTerminal(page: Page) {
  await page.getByRole("button", { name: "New tab", exact: true }).click()
  await page.getByTestId("new-terminal").click()
  await expect(page.locator(".xterm-helper-textarea")).toBeFocused()
}

/** Runs `command` in the focused terminal. */
async function run(page: Page, command: string) {
  await page.keyboard.type(command)
  await page.keyboard.press("Enter")
}

test("a program names its tab, reports progress, copies, and rings a hidden tab", async ({ page, context }, info) => {
  test.skip(info.project.name !== "desktop", "one viewport covers what the page does with OSC")
  await context.grantPermissions(["clipboard-read", "clipboard-write"])
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  await signIn(page)
  await openTerminal(page)
  const tab = page.getByTestId("terminal-tab")

  await run(page, `printf '\\033]2;${TITLE}\\007\\033]9;4;1;42\\007'`)
  await expect(tab).toContainText(TITLE)
  await expect(page.getByTestId("terminal-progress")).toHaveText("42%")

  await run(page, `printf '\\033]52;c;%s\\007' "$(printf '${COPIED}' | base64)"`)
  await expect.poll(() => page.evaluate(() => navigator.clipboard.readText())).toBe(COPIED)

  await run(page, "printf '\\033]9;4;0\\007'; sleep 2; printf '\\007'")
  await expect(page.getByTestId("terminal-progress")).toHaveCount(0)
  await page.getByRole("tab", { name: "Chat", exact: true }).click()
  await expect(page.getByTestId("terminal-attention")).toBeVisible()
  await tab.click()
  await expect(page.getByTestId("terminal-attention")).toHaveCount(0)
  await page.getByTestId("close-terminal").click()
  await expect(tab).toHaveCount(0)
  expect(errors).toEqual([])
})

test("the DOM renderer draws 24-bit colours within the page's policy", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "one viewport covers the renderer")
  await page.addInitScript(() => {
    const violations: string[] = []
    ;(window as unknown as { violations: string[] }).violations = violations
    document.addEventListener("securitypolicyviolation", (event) => violations.push(event.violatedDirective))
    const getContext = HTMLCanvasElement.prototype.getContext
    HTMLCanvasElement.prototype.getContext = function (this: HTMLCanvasElement, kind: string, ...rest: unknown[]) {
      return kind === "webgl2" ? null : getContext.call(this, kind, ...rest)
    } as typeof getContext
  })
  await signIn(page)
  await openTerminal(page)

  await run(page, `printf '\\033[38;2;${RED.join(";")};48;2;${BLUE.join(";")}m${COLOURED}\\033[m\\n'`)
  const cell = page.locator(".xterm-rows span", { hasText: new RegExp(`^${COLOURED}$`) })
  await expect(cell).toHaveCSS("color", `rgb(${RED.join(", ")})`)
  await expect(cell).toHaveCSS("background-color", `rgb(${BLUE.join(", ")})`)
  expect(await page.evaluate(() => (window as unknown as { violations: string[] }).violations)).toEqual([])

  await page.getByTestId("close-terminal").click()
  await expect(page.getByTestId("terminal-tab")).toHaveCount(0)
})
