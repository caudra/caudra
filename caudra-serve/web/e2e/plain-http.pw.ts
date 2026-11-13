import { test, expect } from "@playwright/test"
import { execFile } from "node:child_process"
import { access, mkdir, readFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { SAVE_BUTTON, addScreenshot, canvasClick, grabFixture, openBrowserTab, shot, showScreencast } from "./grab-page"
import { CITE_PROMPT, CITE_QUOTE, CITE_REPLY } from "./model"
import { CITE_LABEL, CITE_REPLY as CITE_REPLY_LABEL } from "../src/chat/cite-source"

const exec = promisify(execFile)
/** What the terminal's program reads after its copy, with focus reporting on. */
const FOCUS_LOG = "focus-reports.log"
const FOCUS_DONE = "focus-reports.done"
/** The report of the terminal losing focus, as `cat -v` shows it. */
const FOCUS_OUT = "^[[O"

test("cite, grab and screenshot add to the composer on a page served over plain HTTP", async ({ page }, info) => {
  test.setTimeout(120_000)
  test.skip(info.project.name !== "desktop", "The insecure origin is the same on every viewport.")
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  test.skip(!runtime.insecureOrigin, "This machine has no IPv4 address other than loopback to serve the page on.")
  const project = join(runtime.project, "plain-http")
  await mkdir(project, { recursive: true })
  await exec("git", ["init", "-b", "plain-http"], { cwd: project, env: runtime.env })
  const app = await grabFixture()
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  try {
    const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
    await page.goto(`${runtime.insecureOrigin}/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
    expect(await page.evaluate(() => [isSecureContext, typeof crypto.randomUUID, typeof navigator.clipboard])).toEqual([false, "undefined", "undefined"])
    await expect(page.getByTestId("new-session-flow")).toBeVisible()
    if (!await page.getByTestId("cwd").isVisible()) await page.getByText("Advanced directory", { exact: true }).click()
    await page.getByTestId("cwd").fill(project)
    await page.getByTestId("new-session").click()
    const input = page.getByTestId("prompt")
    await input.fill(CITE_PROMPT)
    await input.press("Enter")
    const reply = page.getByTestId("agent-message").filter({ hasText: CITE_REPLY })
    await reply.getByText(CITE_REPLY).click({ clickCount: 3 })
    await page.getByRole("button", { name: CITE_LABEL, exact: true }).click()
    const chips = page.getByTestId("context-chip")
    await expect(chips.filter({ hasText: CITE_REPLY_LABEL })).toContainText(CITE_QUOTE)

    await openBrowserTab(page, app.url)
    await showScreencast(page)
    await page.getByRole("button", { name: "Grab", exact: true }).click()
    await canvasClick(page, SAVE_BUTTON, false)
    await expect(page.locator("[data-sonner-toast]").filter({ hasText: /Added .*save.* to / })).toBeVisible()
    await page.getByRole("button", { name: "Screenshot", exact: true }).click()
    await page.getByRole("menuitem", { name: "Visible page" }).click()
    await addScreenshot(page)
    const added = page.locator("[data-sonner-toast]").filter({ hasText: "visible page with its elements" })
    await expect(added).toBeVisible()
    await added.getByRole("button", { name: "Open chat" }).click()

    await expect(chips.filter({ hasText: /save/ })).toHaveCount(1)
    await expect(chips.filter({ hasText: "Screenshot elements" })).toHaveCount(1)
    await expect(page.getByTestId("attachment-chip").filter({ hasText: "Screenshot of" })).toHaveCount(1)
    await shot(page, `${info.project.name}-plain-http-chips`)

    await page.getByTestId("scope").filter({ visible: true }).click()
    await page.getByTestId("project").filter({ hasText: /^plain-http$/ }).click({ button: "right" })
    await page.getByRole("menuitem", { name: "Copy path", exact: true }).click()
    await expect(page.locator("[data-sonner-toast]").filter({ hasText: "Path copied" })).toBeVisible()
    await page.keyboard.press("Escape")
    await input.fill("")
    await input.focus()
    await page.keyboard.press("ControlOrMeta+V")
    await expect(input).toHaveValue(project)

    await page.getByRole("button", { name: "New tab", exact: true }).click()
    await page.getByTestId("new-terminal").click()
    await expect(page.locator(".xterm-helper-textarea")).toBeFocused()
    await page.keyboard.type(`printf '\\e[?1004h\\e]52;c;%s\\a' "$(printf hi | base64)"; stty -icanon -echo min 0 time 20; cat -v > ${FOCUS_LOG}; stty sane; printf '\\e[?1004l'; touch ${FOCUS_DONE}`)
    await page.keyboard.press("Enter")
    await expect(page.locator("[data-sonner-toast]").filter({ hasText: "The terminal copied 2 characters" })).toBeVisible()
    await expect.poll(() => access(join(project, FOCUS_DONE)).then(() => true, () => false), { timeout: 10_000 }).toBe(true)
    expect(await readFile(join(project, FOCUS_LOG), "utf8")).not.toContain(FOCUS_OUT)
    await page.getByTestId("close-terminal").click()
    await input.fill("")
    await input.focus()
    await page.keyboard.press("ControlOrMeta+V")
    await expect(input).toHaveValue("hi")
    expect(errors).toEqual([])
  } finally {
    await app.close()
  }
})
