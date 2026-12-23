import { test, expect, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readdir, readFile, writeFile } from "node:fs/promises"
import { dirname, join } from "node:path"
import { promisify } from "node:util"
import { startSession } from "./actions"

const DISK_TIMEOUT = 20_000
const DRAG_STEPS = 8
const EDGE_INSET = 12
const MENU = '[data-slot="context-menu-content"]'
const FILES = ["a.ts", "b.ts", "c.ts", "notes.md", "lib/c.ts", "lib/deep/z.ts", "src/keep.ts"]
const exec = promisify(execFile)

declare global {
  interface Window {
    mostMenus: number
  }
}

const row = (page: Page, path: string) => page.locator(`[data-tree-row][data-path="${path}"]`)
const fileTab = (scope: Page | Locator, path: string) => scope.locator(`[data-testid="file-tab"][data-path="${path}"]`)
const toast = (page: Page, text: string) => page.locator("[data-sonner-toast]").filter({ hasText: text })

async function moveTo(page: Page, target: Locator, edge: "middle" | "right" = "middle") {
  const box = (await target.boundingBox())!
  await page.mouse.move(edge === "right" ? box.x + box.width - EDGE_INSET : box.x + box.width / 2, box.y + box.height / 2, { steps: DRAG_STEPS })
}

async function drag(page: Page, from: Locator, to: Locator, edge?: "middle" | "right") {
  await from.hover()
  await page.mouse.down()
  await moveTo(page, to, edge)
  await page.mouse.up()
}

test("drag files of the Files tree into folders, panes and the chat", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "dragging files needs a fine pointer")
  test.setTimeout(180_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, "workbench-move")
  for (const file of FILES) {
    await mkdir(dirname(join(root, file)), { recursive: true })
    await writeFile(join(root, file), `${file}\n`)
  }
  const onDisk = (folder: string) => expect.poll(async () => (await readdir(join(root, folder))).toSorted(), { timeout: DISK_TIMEOUT })
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, root)
  await page.goto(`${new URL(page.url()).pathname}?panel=files`)
  await expect(row(page, "a.ts")).toBeVisible()

  await test.step("a second right-click replaces the first menu", async () => {
    await page.evaluate((menu) => {
      window.mostMenus = 0
      new MutationObserver(() => {
        window.mostMenus = Math.max(window.mostMenus, document.querySelectorAll(menu).length)
      }).observe(document.body, { childList: true, subtree: true })
    }, MENU)
    await row(page, "a.ts").click({ button: "right" })
    await expect(page.locator(MENU)).toHaveCount(1)
    const second = (await row(page, "notes.md").boundingBox())!
    await page.mouse.click(second.x + EDGE_INSET, second.y + second.height / 2, { button: "right" })
    await expect(page.locator(MENU)).toHaveCount(1)
    expect(await page.evaluate(() => window.mostMenus)).toBe(1)
    await page.keyboard.press("Escape")
    await expect(page.locator(MENU)).toHaveCount(0)
  })

  await test.step("files dropped on the message box are mentioned", async () => {
    const composer = page.locator("[data-mention-target]")
    await row(page, "notes.md").hover()
    await page.mouse.down()
    await moveTo(page, composer)
    await expect(page.getByTestId("drop-overlay")).toBeVisible()
    await page.mouse.up()
    await expect(composer.getByRole("button", { name: /^Remove .*notes\.md/ })).toBeVisible()
    await expect(fileTab(page, "notes.md")).toHaveCount(0)
  })

  await test.step("a closed folder opens under a held file, and the open tab follows the move and its Undo", async () => {
    await row(page, "a.ts").dblclick()
    await expect(fileTab(page, "a.ts")).toBeVisible()
    await row(page, "a.ts").hover()
    await page.mouse.down()
    await moveTo(page, row(page, "lib"))
    await expect(row(page, "lib/deep")).toBeVisible()
    await moveTo(page, row(page, "lib"))
    await page.mouse.up()
    await onDisk("lib").toEqual(["a.ts", "c.ts", "deep"])
    await expect(row(page, "lib/a.ts")).toBeVisible()
    await expect(fileTab(page, "lib/a.ts")).toBeVisible()
    await expect(fileTab(page, "a.ts")).toHaveCount(0)

    await toast(page, "Moved a.ts to lib").getByRole("button", { name: "Undo", exact: true }).click()
    await onDisk("lib").toEqual(["c.ts", "deep"])
    await expect(row(page, "a.ts")).toBeVisible()
    await expect(fileTab(page, "a.ts")).toBeVisible()
  })

  await test.step("a drag of a picked row takes every picked row", async () => {
    await row(page, "a.ts").click()
    await row(page, "b.ts").click({ modifiers: ["Control"] })
    await drag(page, row(page, "b.ts"), row(page, "src"))
    await onDisk("src").toEqual(["a.ts", "b.ts", "keep.ts"])
    await expect(toast(page, "Moved 2 items to src")).toBeVisible()
    await expect(row(page, "src/b.ts")).toBeVisible()
  })

  await test.step("a name in the way asks before it is replaced", async () => {
    await drag(page, row(page, "c.ts"), row(page, "lib"))
    const ask = page.getByRole("alertdialog", { name: "An item already exists in lib" })
    await expect(ask).toContainText("deleted permanently")
    expect(await readFile(join(root, "lib/c.ts"), "utf8")).toBe("lib/c.ts\n")
    await ask.getByRole("button", { name: "Replace", exact: true }).click()
    await expect.poll(() => readFile(join(root, "lib/c.ts"), "utf8"), { timeout: DISK_TIMEOUT }).toBe("c.ts\n")
    await onDisk("").toEqual(["lib", "notes.md", "src"])
    await expect(row(page, "c.ts")).toHaveCount(0)
  })

  await test.step("Ctrl copies", async () => {
    await row(page, "notes.md").hover()
    await page.mouse.down()
    await page.keyboard.down("Control")
    await moveTo(page, row(page, "lib"))
    await page.mouse.up()
    await page.keyboard.up("Control")
    await onDisk("lib").toEqual(["c.ts", "deep", "notes.md"])
    await expect(row(page, "lib/notes.md")).toBeVisible()
    await onDisk("").toEqual(["lib", "notes.md", "src"])
  })

  await test.step("a file dropped on a pane's edge opens beside it", async () => {
    const panes = page.getByTestId("center-pane")
    await drag(page, row(page, "notes.md"), panes, "right")
    await expect(panes).toHaveCount(2)
    await expect(fileTab(panes.nth(1), "notes.md")).toHaveAttribute("aria-selected", "true")
    await onDisk("").toEqual(["lib", "notes.md", "src"])
  })

  expect(errors).toEqual([])
})
