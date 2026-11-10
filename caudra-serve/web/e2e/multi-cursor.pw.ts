import { test, expect, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

const FILE = "multi.txt"
const LINES = ["foo one", "foo two", "foo three", "alpha", "beta", "gamma"]
const PLATFORMS = { linux: "Linux x86_64", win: "Win32", mac: "MacIntel" } as const
const exec = promisify(execFile)

async function openEditor(page: Page, platform: keyof typeof PLATFORMS) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, `multi-cursor-${platform}`)
  await mkdir(root, { recursive: true })
  await writeFile(join(root, FILE), `${LINES.join("\n")}\n`)
  await exec("git", ["init", "-b", "multi-cursor"], { cwd: root, env: runtime.env })
  await page.addInitScript(value => Object.defineProperty(Navigator.prototype, "platform", { get: () => value }), PLATFORMS[platform])
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  if (!await page.getByTestId("cwd").isVisible()) await page.getByText("Advanced directory", { exact: true }).click()
  await page.getByTestId("cwd").fill(root)
  await page.getByTestId("new-session").click()
  await expect(page.getByTestId("prompt")).toBeVisible()
  await page.waitForURL(/\/sessions\/[^/?]+/)
  await page.goto(`${new URL(page.url()).pathname}?file=${FILE}`)
  const editor = page.getByRole("textbox", { name: `Editor for ${FILE}`, exact: true })
  await expect(editor).toContainText("foo three")
  return editor
}

function expectations(page: Page, editor: Locator) {
  const cursors = page.locator(".cm-editor", { has: editor }).locator(".cm-cursor")
  return {
    lines: (expected: string[]) => expect.poll(() => editor.locator(".cm-line").allTextContents()).toEqual([...expected, ""]),
    cursors: (count: number) => expect(cursors).toHaveCount(count),
  }
}

for (const platform of Object.keys(PLATFORMS) as (keyof typeof PLATFORMS)[]) {
  test(`VS Code multi-cursor keys on ${platform}`, async ({ page }, info) => {
    test.skip(info.project.name !== "desktop", "the keys need a hardware keyboard and a fine pointer")
    const editor = await openEditor(page, platform)
    const { lines, cursors } = expectations(page, editor)
    const mod = platform === "mac" ? "Meta" : "Control"
    const top = () => editor.press(`${mod}+Home`)

    await top()
    for (let index = 0; index < 3; index++) await editor.press(`${mod}+d`)
    await cursors(3)
    await page.keyboard.type("bar")
    await lines(["bar one", "bar two", "bar three", "alpha", "beta", "gamma"])
    await editor.press("Escape")
    await cursors(1)

    await top()
    await editor.press(`${mod}+d`)
    await editor.press(`${mod}+k`)
    await editor.press(`${mod}+d`)
    await cursors(1)
    await page.keyboard.type("baz")
    await lines(["bar one", "baz two", "bar three", "alpha", "beta", "gamma"])

    await top()
    await editor.press(`${mod}+d`)
    await editor.press(`${mod}+F2`)
    await cursors(2)
    await page.keyboard.type("qux")
    await lines(["qux one", "baz two", "qux three", "alpha", "beta", "gamma"])
    await editor.press("Escape")

    await editor.locator(".cm-line", { hasText: "alpha" }).click({ position: { x: 1, y: 5 } })
    await editor.locator(".cm-line", { hasText: "beta" }).click({ position: { x: 1, y: 5 }, modifiers: ["Alt"] })
    await cursors(2)
    await page.keyboard.type("X")
    await lines(["qux one", "baz two", "qux three", "Xalpha", "Xbeta", "gamma"])
    await editor.press("Escape")
    await cursors(1)

    const addCursorBelow = { linux: "Shift+Alt+ArrowDown", win: "Control+Alt+ArrowDown", mac: "Meta+Alt+ArrowDown" }[platform]
    const copyLineDown = { linux: "Control+Shift+Alt+ArrowDown", win: "Shift+Alt+ArrowDown", mac: "Shift+Alt+ArrowDown" }[platform]
    await top()
    await editor.press(addCursorBelow)
    await cursors(2)
    await page.keyboard.type("1")
    await lines(["1qux one", "1baz two", "qux three", "Xalpha", "Xbeta", "gamma"])
    await editor.press("Escape")
    await top()
    await editor.press(copyLineDown)
    await lines(["1qux one", "1qux one", "1baz two", "qux three", "Xalpha", "Xbeta", "gamma"])

    if (platform === "linux") {
      await top()
      await editor.press("Control+Shift+ArrowDown")
      await editor.press("Control+Shift+ArrowDown")
      await cursors(3)
      await editor.press("Escape")
      await top()
      await editor.press("Control+Alt+ArrowDown")
      await cursors(1)
      await page.keyboard.type("2")
      await expect.poll(async () => (await editor.locator(".cm-line").allTextContents()).filter(line => line.includes("2"))).toHaveLength(1)
      return
    }

    const column = platform === "mac" ? "Meta+Shift+Alt" : "Control+Shift+Alt"
    await top()
    for (const key of ["ArrowRight", "ArrowRight", "ArrowDown", "ArrowDown"]) await editor.press(`${column}+${key}`)
    await cursors(3)
    await page.keyboard.type("Z")
    await lines(["Zux one", "Zux one", "Zaz two", "qux three", "Xalpha", "Xbeta", "gamma"])
    await editor.press("Escape")

    if (platform === "mac") {
      await top()
      await editor.press("Shift+ArrowDown")
      await editor.press("Shift+ArrowDown")
      await editor.press("Shift+Alt+KeyI")
      await cursors(2)
      await page.keyboard.type(";")
      await lines(["Zux one;", "Zux one;", "Zaz two", "qux three", "Xalpha", "Xbeta", "gamma"])
      await editor.press("Escape")
      await top()
      await editor.press("Meta+Shift+ArrowDown")
      await cursors(1)
      await page.keyboard.type("Q")
      await expect.poll(() => editor.locator(".cm-line").allTextContents()).toEqual(["Q"])
    }
  })
}
