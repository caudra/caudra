import { test, expect, type Locator } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

const FILE = "main.rs"
const SOURCE = "/// Returns the total.\nfn total() -> i32 { 1 }\n\nfn main() {\n    let value = total();\n}\n"
const DIAGNOSTIC = ".cm-lintRange-error, .cm-lintPoint-error"
const exec = promisify(execFile)

async function wordPosition(line: Locator, word: string) {
  return line.evaluate((element, word) => {
    const walker = document.createTreeWalker(element, NodeFilter.SHOW_TEXT)
    while (walker.nextNode()) {
      const offset = walker.currentNode.textContent?.indexOf(word) ?? -1
      if (offset < 0) continue
      const range = document.createRange()
      range.setStart(walker.currentNode, offset)
      range.setEnd(walker.currentNode, offset + word.length)
      const rect = range.getBoundingClientRect()
      return { x: rect.x + rect.width / 2, y: rect.y + rect.height / 2 }
    }
    throw new Error(`No ${word} in the editor line`)
  }, word)
}

test("syntax squiggles clear after fixing a draft, hover stays interactive, and Ctrl-click opens its definition", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "Desktop pointer and keyboard interaction")
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, "editor-intel")
  await mkdir(root, { recursive: true })
  await writeFile(join(root, FILE), SOURCE)
  await exec("git", ["init", "-b", "editor-intel"], { cwd: root, env: runtime.env })
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  if (!await page.getByTestId("cwd").isVisible()) await page.getByText("Advanced directory", { exact: true }).click()
  await page.getByTestId("cwd").fill(root)
  await page.getByTestId("new-session").click()
  await expect(page.getByTestId("prompt")).toBeVisible()
  await page.waitForURL(/\/sessions\/[^/?]+/)
  const connecting = page.waitForEvent("websocket", socket => socket.url().includes("/intel/connect"))
  await page.goto(`${new URL(page.url()).pathname}?file=${FILE}`)
  const socket = await connecting
  const editor = page.getByRole("textbox", { name: `Editor for ${FILE}`, exact: true })
  await expect(editor).toContainText("fn main")
  await expect(page.locator(".cm-gutter-lint")).toBeVisible()
  const call = editor.locator(".cm-line").filter({ hasText: "let value" })
  await call.click()
  await editor.press("End")
  await editor.press("Backspace")
  await expect(page.locator(DIAGNOSTIC)).toHaveCount(1)
  const acknowledged = socket.waitForEvent("framereceived", event => JSON.parse(String(event.payload)).type === "ack")
  await editor.press("Control+End")
  await page.keyboard.type("// another edit\n")
  await acknowledged
  await expect(page.locator(DIAGNOSTIC)).toHaveCount(1)
  await call.click()
  await editor.press("End")
  await page.keyboard.type(";")
  await expect(page.locator(DIAGNOSTIC)).toHaveCount(0)
  // The subsequent query waits for the fixed revision's acknowledgement.
  const position = await wordPosition(call, "total")
  await page.mouse.move(position.x, position.y)
  const tooltip = page.locator(".cm-intel-tooltip")
  await expect(tooltip).toContainText("fn total() -> i32")
  await expect(tooltip).toContainText("Returns the total")
  await tooltip.getByRole("button", { name: "Count references" }).hover()
  await expect(tooltip).toBeVisible()
  await tooltip.getByRole("button", { name: "Count references" }).click()
  await expect(tooltip).toContainText("references (approximate)")
  await page.keyboard.down("Control")
  await page.mouse.move(position.x, position.y)
  await expect(page.locator(".cm-intel-link")).toHaveText("total")
  await page.mouse.click(position.x, position.y)
  await page.keyboard.up("Control")
  await expect(editor.locator(".cm-activeLine")).toContainText("fn total")
  await editor.locator(".cm-line").last().hover()
  await expect(tooltip).toHaveCount(0)
  await editor.press("Control+k")
  await editor.press("Control+i")
  await expect(tooltip).toContainText("fn total() -> i32")
  await editor.press("Escape")
  await expect(tooltip).toHaveCount(0)
  expect(await readFile(join(root, FILE), "utf8")).toBe(SOURCE)
})
