import { test, expect, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

const FILE = "wrap.ts"
const INDENT = "    "
const LONG = `${INDENT}const words = "${Array.from({ length: 80 }, (_, index) => `word${index}`).join(" ")}"`
const LINES = ["function wrap() {", LONG, "}"]
const DIFF_FILE = "diff.ts"
const BEFORE = ["first", `const removed = "${"old ".repeat(70)}"`, "middle", `  const kept = "${"same ".repeat(60)}"`, "last"]
const AFTER = ["first", "const added = 1", "middle", BEFORE[3], "last"]
const PLATFORMS = { linux: "Linux x86_64", win: "Win32", mac: "MacIntel" } as const
/** Pixels two rows may differ by and still read as level. */
const LEVEL = 1.5
const SIDES_DRAG = 200
const HANDLE_GRAB = 8
const exec = promisify(execFile)

async function openSession(page: Page, name: string, platform: string, files: (root: string, git: (...args: string[]) => Promise<string>) => Promise<void>) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, name)
  const git = async (...args: string[]) => (await exec("git", args, { cwd: root, env: runtime.env })).stdout.trim()
  await mkdir(root, { recursive: true })
  await git("init", "-b", name)
  await files(root, git)
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  page.on("console", message => { if (message.type() === "error" && message.text().includes("Content Security Policy")) errors.push(message.text()) })
  await page.addInitScript(value => Object.defineProperty(Navigator.prototype, "platform", { get: () => value }), platform)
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

/** How many rows `line` takes, and how far its second row starts from where its text does. */
function rows(line: Locator) {
  return line.evaluate(element => {
    const walker = document.createTreeWalker(element, NodeFilter.SHOW_TEXT)
    const characters: DOMRect[] = []
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
      for (let index = 0; index < node.textContent!.length; index++) {
        const range = document.createRange()
        range.setStart(node, index)
        range.setEnd(node, index + 1)
        const rect = range.getClientRects()[0]
        if (rect) characters.push(rect)
      }
    }
    const tops = [...new Set(characters.map(rect => Math.round(rect.top)))]
    const text = characters[element.textContent!.search(/\S/)]!
    const second = characters.find(rect => Math.round(rect.top) === tops[1])
    return { count: tops.length, hang: second ? Math.abs(second.left - text.left) : null }
  })
}

const topOf = (side: Locator, text: string) => side.locator(".cm-line", { hasText: text }).evaluate(element => element.getBoundingClientRect().top)

for (const [platform, navigatorPlatform] of Object.entries(PLATFORMS)) {
  test(`Alt+Z wraps long lines under their indent on ${platform}`, async ({ page }, info) => {
    test.skip(info.project.name !== "desktop", "the keys need a hardware keyboard")
    const { session, errors } = await openSession(page, `word-wrap-${platform}`, navigatorPlatform, root => writeFile(join(root, FILE), `${LINES.join("\n")}\n`))
    await page.goto(`${session}?file=${FILE}`)
    const editor = page.getByRole("textbox", { name: `Editor for ${FILE}`, exact: true })
    const long = editor.locator(".cm-line").nth(1)
    const wrapItem = async () => {
      await page.getByRole("button", { name: "Tab actions", exact: true }).click()
      return page.getByRole("menuitemcheckbox", { name: /^Wrap/ })
    }
    const expectWrap = async (checked: boolean) => {
      await expect(await wrapItem()).toHaveAttribute("aria-checked", String(checked))
      await page.keyboard.press("Escape")
    }
    await expect(long).toContainText("word79")
    await expectWrap(false)
    expect((await rows(long)).count).toBe(1)

    await editor.locator(".cm-line").first().click()
    if (platform === "mac") {
      await editor.evaluate(element => element.dispatchEvent(new KeyboardEvent("keydown", { key: "Ω", code: "KeyZ", altKey: true, bubbles: true, cancelable: true })))
    } else await editor.press("Alt+z")
    await expectWrap(true)
    await expect.poll(async () => (await rows(long)).count).toBeGreaterThan(2)
    expect((await rows(long)).hang).toBeLessThan(LEVEL)

    await long.click({ position: { x: 2, y: 5 } })
    await editor.press("Home")
    await editor.press("End")
    await page.keyboard.type("|")
    await expect(long).toContainText("|")
    expect((await long.textContent())!.endsWith("|")).toBe(false)
    await long.click({ position: { x: 2, y: 5 } })
    await editor.press("End")
    await editor.press("End")
    await page.keyboard.type("!")
    await expect.poll(async () => (await long.textContent())!.endsWith("!")).toBe(true)

    await page.reload()
    await expectWrap(true)
    await expect.poll(async () => (await rows(long)).count).toBeGreaterThan(2)
    await (await wrapItem()).click()
    await expectWrap(false)
    await expect.poll(async () => (await rows(long)).count).toBe(1)
    expect(errors).toEqual([])
  })
}

test("wrapped diffs keep paired lines level and deleted rows numbered", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "side by side needs a wide pane")
  const { session, errors } = await openSession(page, "word-wrap-diff", PLATFORMS.linux, async (root, git) => {
    await git("config", "user.name", "Wrap test")
    await git("config", "user.email", "wrap@example.invalid")
    await git("config", "commit.gpgsign", "false")
    await writeFile(join(root, DIFF_FILE), `${BEFORE.join("\n")}\n`)
    await git("add", ".")
    await git("commit", "-m", "test: wrap fixture")
    await writeFile(join(root, DIFF_FILE), `${AFTER.join("\n")}\n`)
  })
  await page.goto(`${session}?diff=${DIFF_FILE}`)
  const diff = page.getByRole("region", { name: `Diff for ${DIFF_FILE}`, exact: true })
  await expect(diff).toContainText("const added")
  await page.getByRole("radiogroup", { name: "Diff layout", exact: true }).getByRole("radio", { name: "Split", exact: true }).click()
  await expect(diff).toHaveAttribute("data-layout", "split")
  const before = diff.getByRole("textbox", { name: `Before ${DIFF_FILE}`, exact: true })
  const after = diff.getByRole("textbox", { name: `After ${DIFF_FILE}`, exact: true })
  const level = (text: string) => expect.poll(async () => Math.abs(await topOf(before, text) - await topOf(after, text))).toBeLessThan(LEVEL)

  await page.keyboard.press("Alt+z")
  await expect(diff.getByRole("button", { name: "Wrap", exact: true })).toHaveAttribute("aria-pressed", "true")
  await expect.poll(async () => (await rows(before.locator(".cm-line", { hasText: "removed" }))).count).toBeGreaterThan(2)
  await level("middle")
  await level("last")

  const handle = diff.getByRole("separator", { name: "Resize diff sides", exact: true })
  const grip = (await handle.boundingBox())!
  await page.mouse.move(grip.x + grip.width / 2, grip.y + HANDLE_GRAB)
  await page.mouse.down()
  await page.mouse.move(grip.x + grip.width / 2 - SIDES_DRAG, grip.y + HANDLE_GRAB, { steps: 5 })
  await page.mouse.up()
  await expect.poll(async () => (await rows(before.locator(".cm-line", { hasText: "kept" }))).count).toBeGreaterThan((await rows(after.locator(".cm-line", { hasText: "kept" }))).count)
  await level("middle")
  await level("last")
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, "word-wrap-split.png"), animations: "disabled" })

  await page.getByRole("radiogroup", { name: "Diff layout", exact: true }).getByRole("radio", { name: "Unified", exact: true }).click()
  await expect(diff).toHaveAttribute("data-layout", "unified")
  const deleted = diff.locator(".dv-deleted-line").first()
  await expect.poll(async () => (await rows(deleted)).count).toBeGreaterThan(2)
  const row = await deleted.getAttribute("data-row")
  for (const gutter of [".cm-lineNumbers", ".dv-old-numbers"]) {
    await expect.poll(async () => Math.abs(await diff.locator(`${gutter} [data-row="${row}"]`).evaluate(cell => cell.getBoundingClientRect().height) - await deleted.evaluate(line => line.getBoundingClientRect().height))).toBeLessThan(LEVEL)
  }
  expect(errors).toEqual([])
})
