import { test, expect, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { chooseTab, closeTabList, expectTabCount, openNewTab, openTabActions, tabPaths, tabsOf } from "./tabs"
import { startSession } from "./actions"

const DRAG_STEPS = 8
const SLOW_DRAG_MS = 1200
const EDGE_INSET = 12
const SIZE_TOLERANCE = 2
const DRAFT = "// kept across a reload"
const exec = promisify(execFile)

async function signIn(page: Page, cwd?: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, cwd ?? runtime.project)
}

async function repository(name: string, files: string[]): Promise<string> {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, name)
  const git = (...args: string[]) => exec("git", args, { cwd: root, env: runtime.env })
  await mkdir(root, { recursive: true })
  for (const file of files) await writeFile(join(root, file), `export const name = "${file}"\n`)
  await git("init", "-b", "main")
  await git("config", "user.name", "Center test")
  await git("config", "user.email", "center@example.invalid")
  await git("config", "commit.gpgsign", "false")
  await git("add", ".")
  await git("commit", "-m", "test: fixture")
  return root
}

async function dragToRightEdge(page: Page, tab: Locator, pane: Locator, holdMs = 0) {
  const box = (await pane.boundingBox())!
  await tab.hover()
  await page.mouse.down()
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2, { steps: DRAG_STEPS })
  await expect(page.getByTestId("pane-drop-target")).toBeVisible()
  if (holdMs) {
    const focus = await page.evaluateHandle(() => document.activeElement)
    await page.waitForTimeout(holdMs)
    await tab.dispatchEvent("contextmenu")
    await expect(page.getByRole("menu")).toHaveCount(0)
    expect(await page.evaluate((before) => document.activeElement === before, focus)).toBe(true)
  }
  await page.mouse.move(box.x + box.width - EDGE_INSET, box.y + box.height / 2, { steps: DRAG_STEPS })
  await page.mouse.up()
}

test("a slow tab drag splits a pane without opening its menu, the split resizes and survives a reload, and the menu joins it back", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "dragging tabs needs a fine pointer")
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  await signIn(page)
  const panes = page.getByTestId("center-pane")
  await expect(panes).toHaveCount(1)
  await openNewTab(page, "new-terminal")
  const terminalTab = page.getByTestId("terminal-tab")
  await expect(terminalTab).toHaveAttribute("aria-selected", "true")
  await expect(page.locator(".xterm-helper-textarea")).toBeFocused()

  await dragToRightEdge(page, terminalTab, panes, SLOW_DRAG_MS)
  await expect(panes).toHaveCount(2)
  const first = page.getByRole("region", { name: "Pane 1", exact: true })
  const second = page.getByRole("region", { name: "Pane 2", exact: true })
  await expect(first.getByTestId("chat-tab")).toBeVisible()
  await expect(second.getByTestId("terminal-tab")).toBeVisible()
  await expect(page.getByTestId("terminal-screen")).toBeVisible()
  await expect(page.getByTestId("prompt")).toBeVisible()

  const before = (await first.boundingBox())!.width
  const separator = page.getByRole("separator", { name: "Resize pane", exact: true })
  await separator.focus()
  await separator.press("ArrowRight")
  await expect.poll(async () => (await first.boundingBox())!.width).toBeGreaterThan(before)
  const resized = (await first.boundingBox())!.width
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, "center-split.png"), animations: "disabled" })

  await page.reload()
  await expect(panes).toHaveCount(2)
  await expect(second.getByTestId("terminal-tab")).toBeVisible()
  await expect(page.getByTestId("terminal-screen")).toBeVisible()
  await expect.poll(async () => Math.abs((await first.boundingBox())!.width - resized)).toBeLessThan(SIZE_TOLERANCE)

  await openTabActions(page, second)
  await page.getByRole("menuitem", { name: "Move to pane 1", exact: true }).click()
  await expect(panes).toHaveCount(1)
  await expect(terminalTab).toHaveAttribute("aria-selected", "true")
  await page.getByTestId("close-terminal").click()
  await expect(terminalTab).toHaveCount(0)
  await expect(page.getByTestId("chat-tab")).toHaveAttribute("aria-selected", "true")
  expect(errors).toEqual([])
})

test("file actions wait for a sustained hover in the focused window", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "a phone has no hover")
  await signIn(page, await repository("center-hover", ["a.ts", "b.ts"]))
  await page.goto(`${new URL(page.url()).pathname}?panel=files`)
  const action = (name: string) => page.getByRole("button", { name: `Actions for ${name}`, exact: true })
  const tip = page.getByRole("tooltip", { name: /Actions for/ })
  await action("a.ts").hover()
  await expect(tip).toHaveCount(0)
  await expect(tip).toBeVisible()
  await page.mouse.move(0, 0)
  await expect(tip).toHaveCount(0)
  await page.clock.install()
  await action("b.ts").hover()
  await page.evaluate(() => window.dispatchEvent(new Event("blur")))
  await page.clock.runFor(1000)
  await expect(tip).toHaveCount(0)
  await action("b.ts").click()
  await expect(page.getByRole("menuitem", { name: "Rename…" })).toBeVisible()
})

test("files and diffs open as preview tabs that edits keep, split beside the chat, and stay through a reload and a session switch", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "dragging tabs needs a fine pointer")
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const root = await repository(`center-files-${info.project.name}`, ["a.ts", "b.ts", "c.ts"])
  await signIn(page, root)
  const session = new URL(page.url()).pathname
  await page.goto(`${session}?panel=files`)
  const tree = page.getByRole("tree", { name: "Worktree files" })
  const fileTab = (path: string) => page.locator(`[data-testid="file-tab"][data-path="${path}"]`)
  const diffTab = (path: string) => page.locator(`[data-testid="diff-tab"][data-path="${path}"]`)

  await tree.getByRole("treeitem", { name: "a.ts", exact: true }).click()
  await expect(fileTab("a.ts")).toHaveAttribute("data-preview", "true")
  await expect(tree.getByRole("treeitem", { name: "a.ts", exact: true })).toHaveAttribute("aria-current", "true")
  await tree.getByRole("treeitem", { name: "b.ts", exact: true }).click()
  await expect(fileTab("a.ts")).toHaveCount(0)
  await expect(fileTab("b.ts")).toHaveAttribute("aria-selected", "true")
  await fileTab("b.ts").dblclick()
  await expect(fileTab("b.ts")).not.toHaveAttribute("data-preview")
  await tree.getByRole("treeitem", { name: "a.ts", exact: true }).click()
  await expect(fileTab("b.ts")).toHaveCount(1)
  const editor = page.getByRole("textbox", { name: "Editor for a.ts", exact: true })
  await editor.press("Control+End")
  await page.keyboard.type(DRAFT)
  await expect(fileTab("a.ts")).not.toHaveAttribute("data-preview")
  await expect(fileTab("a.ts").getByLabel("Unsaved changes", { exact: true })).toBeVisible()

  const panes = page.getByTestId("center-pane")
  await dragToRightEdge(page, fileTab("a.ts"), panes)
  await expect(panes).toHaveCount(2)
  const second = page.getByRole("region", { name: "Pane 2", exact: true })
  await expect(second.locator('[data-testid="file-tab"][data-path="a.ts"]')).toBeVisible()
  await page.getByRole("region", { name: "Pane 1", exact: true }).getByTestId("chat-tab").click()
  await expect(page.getByTestId("prompt")).toBeVisible()
  await expect(editor).toBeVisible()
  await page.reload()
  await expect(panes).toHaveCount(2)
  await expect(editor).toContainText(DRAFT)
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, "center-file-split.png"), animations: "disabled" })

  await writeFile(join(root, "b.ts"), "export const name = 'changed b'\n")
  await writeFile(join(root, "c.ts"), "export const name = 'changed c'\n")
  await page.getByRole("navigation", { name: "Right panel", exact: true }).getByRole("button", { name: "Changes", exact: true }).click()
  await page.getByRole("region", { name: "Changes", exact: true }).getByRole("button", { name: "Git status M b.ts", exact: true }).click()
  await expect(diffTab("b.ts")).toHaveAttribute("data-preview", "true")
  await expect(page.getByLabel("Diff for b.ts", { exact: true })).toContainText("changed b")
  await page.getByRole("button", { name: "Next changed file", exact: true }).click()
  await expect(diffTab("b.ts")).toHaveCount(0)
  await expect(diffTab("c.ts")).toHaveAttribute("data-preview", "true")
  await expect(page.getByLabel("Diff for c.ts", { exact: true })).toContainText("changed c")

  const other = await repository(`center-other-${info.project.name}`, ["z.ts"])
  await page.getByTestId("sidebar-buttons").getByRole("button", { name: "New session", exact: true }).click()
  expect(await startSession(page, other)).not.toBe(session)
  await expect(fileTab("a.ts").getByTestId("tab-worktree")).toHaveText(`center-files-${info.project.name}`)
  await fileTab("a.ts").click()
  await expect(editor).toContainText(DRAFT)
  expect(errors).toEqual([])
})

test("pinned tabs lead the bar, survive bulk closing and a reload, and answer the tab keys", async ({ page }, info) => {
  const phone = info.project.name !== "desktop"
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const root = await repository(`center-pins-${info.project.name}`, ["a.ts", "b.ts", "c.ts", "d.ts"])
  await signIn(page, root)
  const session = new URL(page.url()).pathname
  const tree = page.getByRole("tree", { name: "Worktree files" })
  const pinned = page.getByTestId("pinned-tabs")
  const fileTab = (path: string, scope: Page | Locator = page) => scope.locator(`[data-testid="file-tab"][data-path="${path}"]`)
  const paths = () => tabPaths(page, '[data-testid="file-tab"]')
  const expectPinned = async (find: (tabs: Locator) => Locator, count: number) => {
    const tabs = phone ? (await tabsOf(page)).locator("[data-tab-id]").filter({ has: page.getByTestId("unpin-tab") }) : pinned
    await expect(find(tabs)).toHaveCount(count)
    await closeTabList(page)
  }
  const showFiles = () => page.goto(`${session}?panel=files`)
  const open = async (path: string) => {
    await showFiles()
    await tree.getByRole("treeitem", { name: path, exact: true }).click()
    await expect(fileTab(path)).toHaveAttribute("aria-selected", "true")
  }
  const choose = async (path: string, item: string) => {
    if (phone) {
      await chooseTab(page, (scope) => fileTab(path, scope))
      await openTabActions(page)
    } else await fileTab(path).click({ button: "right" })
    await page.getByRole("menuitem", { name: item }).click()
  }

  for (const path of ["a.ts", "b.ts"]) {
    await open(path)
    await choose(path, "Pin tab")
  }
  await expectPinned((tabs) => tabs.getByTestId("unpin-tab"), 2)
  await open("c.ts")
  await expect(fileTab("c.ts")).toHaveAttribute("data-preview", "true")
  expect(await paths()).toEqual(["a.ts", "b.ts", "c.ts"])
  await expectPinned((tabs) => tabs.locator('[data-path="c.ts"]'), 0)
  const editor = page.getByRole("textbox", { name: "Editor for c.ts", exact: true })
  await editor.press("Control+End")
  await page.keyboard.type(DRAFT)
  await expect(fileTab("c.ts").getByLabel("Unsaved changes", { exact: true })).toBeVisible()
  await open("d.ts")

  await choose("d.ts", "Close all")
  const dialog = page.getByRole("dialog")
  await expect(dialog).toContainText(/Close \d+ tabs\?/)
  await expect(dialog).toContainText("Unsaved edits to c.ts will be lost.")
  await dialog.getByRole("button", { name: "Cancel", exact: true }).click()
  expect(await paths()).toEqual(["a.ts", "b.ts", "c.ts", "d.ts"])
  await choose("d.ts", "Close all")
  await dialog.getByTestId("jump").filter({ hasText: "c.ts" }).click()
  await expect(dialog).toHaveCount(0)
  await expect(fileTab("c.ts")).toHaveAttribute("aria-selected", "true")
  expect(await paths()).toEqual(["a.ts", "b.ts", "c.ts", "d.ts"])
  await choose("c.ts", "Close others")
  await expect.poll(async () => (await dialog.isVisible()) || !(await paths()).includes("d.ts")).toBe(true)
  if (await dialog.isVisible()) await dialog.getByRole("button", { name: "Close tabs", exact: true }).click()
  await expectTabCount(page, (scope) => fileTab("d.ts", scope), 0)
  expect(await paths()).toEqual(["a.ts", "b.ts", "c.ts"])
  await expectTabCount(page, (scope) => scope.getByTestId("chat-tab"), 0)
  await page.goto(session)
  await expect(page.getByTestId("chat-tab")).toHaveAttribute("aria-selected", "true")

  if (!phone) {
    await page.context().grantPermissions(["clipboard-read", "clipboard-write"])
    await choose("a.ts", "Copy relative path")
    await expect(page.locator("[data-sonner-toast]").filter({ hasText: "Relative path copied" })).toBeVisible()
    expect(await page.evaluate(() => navigator.clipboard.readText())).toBe("a.ts")
  }
  await choose("b.ts", "Reveal in Files")
  await expect(tree.getByRole("treeitem", { name: "b.ts", exact: true })).toHaveAttribute("tabindex", "0")
  if (phone) await page.getByRole("button", { name: "Tabs", exact: true }).click()

  if (!phone) {
    const box = (await fileTab("c.ts").boundingBox())!
    await fileTab("b.ts").hover()
    await page.mouse.down()
    await page.mouse.move(box.x + box.width - EDGE_INSET, box.y + box.height / 2, { steps: DRAG_STEPS })
    await page.mouse.up()
    await expect(pinned.getByTestId("unpin-tab")).toHaveCount(1)
    expect(await paths()).toEqual(["a.ts", "c.ts", "b.ts"])
  }
  const kept = phone ? ["a.ts", "b.ts"] : ["a.ts"]
  await page.reload()
  await expectPinned((tabs) => tabs.locator('[data-testid="file-tab"]'), kept.length)
  for (const path of kept) await expectPinned((tabs) => tabs.locator(`[data-path="${path}"]`), 1)

  await chooseTab(page, (scope) => fileTab("c.ts", scope))
  await fileTab("c.ts").focus()
  await page.keyboard.press("Alt+Shift+P")
  await expectPinned((tabs) => tabs.locator('[data-path="c.ts"]'), 1)
  await page.keyboard.press("Alt+W")
  const tabs = await tabsOf(page)
  await expect(fileTab("c.ts", tabs)).toHaveAttribute("aria-selected", "false")
  await expect(fileTab("c.ts", tabs)).toHaveCount(1)
  await closeTabList(page)
  expect(errors).toEqual([])
})
