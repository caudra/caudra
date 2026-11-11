import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

const CTRL_W = "Control+w"
const PROMPT = "explain src/lib/"
const PROMPT_LEFT = "explain src/"
const KEPT = "kept"

/** Whether the page kept each `Ctrl+W` from the browser, which would close an installed app's window. */
function keptFromBrowser(page: Page): Promise<boolean[]> {
  return page.evaluate(() => (window as unknown as { ctrlW: boolean[] }).ctrlW)
}

test("ctrl+w deletes a word in the composer and the terminal, the browser never gets it, and a reload asks first over an unsent prompt", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "one viewport covers the keyboard")
  await page.addInitScript(() => {
    const seen: boolean[] = []
    ;(window as unknown as { ctrlW: boolean[] }).ctrlW = seen
    addEventListener("keydown", (event: KeyboardEvent) => {
      if (event.ctrlKey && event.code === "KeyW") setTimeout(() => seen.push(event.defaultPrevented))
    }, { capture: true })
  })
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  if (!await page.getByTestId("cwd").isVisible()) await page.getByText("Advanced directory", { exact: true }).click()
  await page.getByTestId("cwd").fill(runtime.project)
  await page.getByTestId("new-session").click()

  const prompt = page.getByTestId("prompt")
  await prompt.fill(PROMPT)
  await prompt.press(CTRL_W)
  await expect(prompt).toHaveValue(PROMPT_LEFT)
  await expect.poll(() => keptFromBrowser(page)).toEqual([true])
  const asked: string[] = []
  page.once("dialog", (dialog) => {
    asked.push(dialog.type())
    void dialog.accept()
  })
  await page.reload()
  await expect(prompt).toHaveValue(PROMPT_LEFT)
  expect(asked).toEqual(["beforeunload"])

  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur())
  await page.keyboard.press(CTRL_W)

  const output = join(runtime.project, `word-delete-${info.project.name}.txt`)
  await page.getByRole("button", { name: "New tab", exact: true }).click()
  await page.getByTestId("new-terminal").click()
  await expect(page.locator(".xterm-helper-textarea")).toBeFocused()
  await page.keyboard.type(`echo ${KEPT} dropped`)
  await page.keyboard.press(CTRL_W)
  await page.keyboard.type(`> '${output}'`)
  await page.keyboard.press("Enter")
  await expect.poll(() => readFile(output, "utf8").catch(() => null)).toBe(`${KEPT}\n`)

  await expect.poll(() => keptFromBrowser(page)).toEqual([true, true])
  await page.getByTestId("close-terminal").click()
})
