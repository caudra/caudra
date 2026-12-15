import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

import { startSession } from "./actions"
import { expectTabCount } from "./tabs"

const COMPUTERS_PAGE = "/hub/computers"
const PREDICT_KEY = "caudra-terminal-predict"
const NEVER_PREDICT = "never"
const NAME = "e2e-box"
const TYPED = "hello from the computer"
const TERMINAL_TAB = `[data-testid="terminal-tab"][data-computer="${NAME}"]`

async function signIn(page: Page) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, runtime.project)
}

/** One server serves every project, so the kernel the first project downloads stays installed for the next. */
test("a person downloads the kernel, creates a computer, types in its terminal, then stops and removes it", async ({ page }) => {
  await page.addInitScript(([key, value]) => localStorage.setItem(key, value), [PREDICT_KEY, NEVER_PREDICT])
  await signIn(page)
  await page.goto(COMPUTERS_PAGE)

  const runtime = page.getByTestId("computers-runtime")
  const empty = page.getByTestId("computers-empty")
  await expect(runtime.or(empty)).toBeVisible()
  if (await runtime.isVisible()) {
    await expect(page.getByTestId("computer-new")).toBeDisabled()
    await page.getByTestId("computers-download-kernel").click()
    await expect(runtime).toBeHidden()
  }
  await expect(empty).toBeVisible()

  await page.getByTestId("computer-new").click()
  await page.getByTestId("computer-create-name").fill(NAME)
  await page.getByTestId("computer-create-submit").click()
  await expect(page.getByTestId("computer-create-dialog")).toBeHidden()
  const row = page.locator(`[data-testid="computer-row"][data-computer="${NAME}"]`)
  await expect(row.getByTestId("computer-state")).toHaveAttribute("data-state", "running")

  await row.getByTestId("computer-open-terminal").click()
  const tab = page.locator(TERMINAL_TAB).filter({ visible: true })
  await expect(tab).toBeVisible()
  await page.getByTestId("terminal-screen").click()
  await expect(page.locator(".xterm-helper-textarea")).toBeFocused()
  await page.keyboard.type(TYPED)
  await page.keyboard.press("Enter")
  await expect(page.locator(".xterm-rows")).toContainText(TYPED)
  await page.keyboard.type("exit")
  await page.keyboard.press("Enter")
  await expect(tab).toHaveAttribute("data-exited", "true")
  await page.getByTestId("close-terminal").filter({ visible: true }).click()
  await expectTabCount(page, (scope) => scope.locator(TERMINAL_TAB), 0)

  await page.goto(COMPUTERS_PAGE)
  await row.getByTestId("computer-stop").click()
  await expect(row.getByTestId("computer-start")).toBeVisible()
  await row.getByTestId("computer-remove").click()
  await page.getByTestId("computer-remove-confirm").click()
  await expect(row).toBeHidden()
  await expect(page.getByTestId("computers-empty")).toBeVisible()
})
