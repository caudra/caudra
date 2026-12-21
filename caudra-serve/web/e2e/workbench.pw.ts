import { test, expect, type Locator, type Page, type WebSocketRoute } from "@playwright/test"
import { execFile } from "node:child_process"
import { chmod, mkdir, readFile, rm, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"
import { CANCELLED_LABEL, DOING_LABEL } from "../src/chat/task-states"
import { chooseTheme } from "./settings"
import { startSession } from "./actions"

const ORIGINAL = "export const greeting = 'Hello workbench'\n"
const EDITED = "export const greeting = 'Edited in the browser'\n"
const EXTERNAL = "export const greeting = 'Changed by the agent'\n"
const COMMIT_MESSAGE = "test: save from the browser"
const HOOK_REFUSAL = "Fixture hook rejected this commit"
const DRAFT_AFTER_RESIZE = "export const draft = true"
const DISK_TIMEOUT = 20_000
const TREE_ROW_HEIGHT = 24
const TOUCH_ROW_HEIGHT = 44
const TREE_INDENT = 12
const LONG_FILE_LINES = 400
const STICKY_BODY_LINES = 120
const STICKY_GAP_LINES = 10
const STICKY_HEADERS = ["mod outer {", "impl Thing {", "fn method(&self) {"]
const UNTRACKED = "src/app/fresh.ts"
const IGNORED = "Ignored"
const IGNORED_CONTENTS = "listed, greyed and opened"
const SELECTION_PROBE = { left: 40, width: 80 }
const TOO_NARROW = "Too narrow for side by side"
const SIDES_DRAG = 200
const WIDTH_TOLERANCE = 2
const HANDLE_GRAB = 8
const exec = promisify(execFile)

/** Drags across the first line of a diff side and says whether the selection both exists and
 * shows, comparing a stretch of the line before and after. */
async function dragSelects(page: Page, side: Locator) {
  const line = side.locator(".cm-line").first()
  await expect(line).toBeVisible()
  const box: DOMRect = await line.evaluate(element => element.getBoundingClientRect().toJSON())
  const probe = { x: box.x + SELECTION_PROBE.left, y: box.y, width: SELECTION_PROBE.width, height: box.height }
  const unselected = await page.screenshot({ clip: probe, animations: "disabled" })
  await page.mouse.move(box.x + 1, box.y + box.height / 2)
  await page.mouse.down()
  await page.mouse.move(box.x + box.width - 1, box.y + box.height / 2, { steps: 5 })
  await page.mouse.up()
  const selected = await page.screenshot({ clip: probe, animations: "disabled" })
  return await page.evaluate(() => String(getSelection()) !== "") && !selected.equals(unselected)
}

test("edit, watch, resolve a conflict, search, stage, commit with hooks, and review diffs", async ({ page }, info) => {
  test.setTimeout(120_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, `workbench-${info.project.name}`)
  const git = async (...args: string[]) => (await exec("git", args, { cwd: root, env: runtime.env })).stdout.trim()
  await mkdir(join(root, "src", "app"), { recursive: true })
  await writeFile(join(root, "src", "app", "main.ts"), ORIGINAL)
  await writeFile(join(root, "README.md"), "# Workbench fixture\n\nA local project for browser checks.\n\n- Files\n  - Markdown previews\n\n## Tasks\n\n- [o] Draw task states\n- [-] Drop old markers\n")
  await writeFile(join(root, ".gitignore"), "ignored.txt\n")
  await writeFile(join(root, "ignored.txt"), `${IGNORED_CONTENTS}\n`)
  await writeFile(join(root, "image.bin"), new Uint8Array([0, 1, 2, 3]))
  await writeFile(join(root, "long.ts"), Array.from({ length: LONG_FILE_LINES }, (_, index) => `export const line${index + 1} = ${index + 1}`).join("\n"))
  const indented = (indent: string, count: number, line: (index: number) => string) => Array.from({ length: count }, (_, index) => `${indent}${line(index + 1)}\n`).join("")
  await writeFile(join(root, "sticky.rs"), `mod outer {\n${indented("    ", STICKY_GAP_LINES, index => `// outer ${index}`)}    impl Thing {\n${indented("        ", STICKY_GAP_LINES, index => `// thing ${index}`)}        fn method(&self) {\n${indented("            ", STICKY_BODY_LINES, index => `work(${index});`)}        }\n    }\n}\n`)
  await git("init", "-b", "workbench-test")
  await git("config", "user.name", "Workbench test")
  await git("config", "user.email", "workbench@example.invalid")
  await git("config", "commit.gpgsign", "false")
  await git("add", ".")
  await git("commit", "-m", "test: initial fixture")
  const hook = join(root, ".git", "hooks", "pre-commit")
  await writeFile(hook, `#!/bin/sh\necho ran >> .git/hook-runs\nif test -f .git/reject; then echo '${HOOK_REFUSAL}' >&2; exit 1; fi\n`)
  await chmod(hook, 0o700)
  const errors: string[] = []
  const assets: string[] = []
  const external: string[] = []
  const watchers: WebSocketRoute[] = []
  await page.routeWebSocket(/\/watch\/connect(\?|$)/, socket => { socket.connectToServer(); watchers.push(socket) })
  page.on("pageerror", error => errors.push(error.message))
  page.on("console", message => { if (message.type() === "error" && message.text().includes("Content Security Policy")) errors.push(message.text()) })
  page.on("request", request => { const url = new URL(request.url()); if (url.pathname.startsWith("/assets/")) assets.push(url.pathname); if (url.origin !== runtime.origin) external.push(url.origin) })
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, root)
  expect(assets.some(path => /code-editor|diff-view|worker-portable/.test(path))).toBe(false)
  const session = new URL(page.url()).pathname
  const phone = info.project.name === "phone"
  const showFiles = async () => { if (phone) await page.getByRole("navigation", { name: "Workspace", exact: true }).getByRole("button", { name: "Files", exact: true }).click() }
  await page.goto(`${session}?panel=files`)
  const tree = page.getByRole("tree", { name: "Worktree files" })
  await expect(tree).toBeVisible()
  const ignored = tree.getByRole("treeitem", { name: "ignored.txt", exact: true })
  await expect(ignored).toHaveAccessibleDescription(IGNORED)
  await expect(tree.getByRole("treeitem", { name: ".gitignore", exact: true })).not.toHaveAccessibleDescription(IGNORED)
  await ignored.click()
  await expect(page.getByRole("textbox", { name: "Editor for ignored.txt", exact: true })).toContainText(IGNORED_CONTENTS)
  await showFiles()
  await tree.getByRole("treeitem", { name: "src", exact: true }).click()
  await expect(tree.getByRole("treeitem", { name: "src/app", exact: true })).toBeVisible()
  const labelX = async (name: string) => (await tree.getByRole("treeitem", { name, exact: true }).getByText(name, { exact: true }).boundingBox())!.x
  const folderX = await labelX("src/app")
  expect(await labelX("README.md")).toBeCloseTo(folderX)
  expect(await labelX("main.ts")).toBeCloseTo(folderX + TREE_INDENT)
  await tree.getByRole("treeitem", { name: "main.ts", exact: true }).click()
  const editor = page.getByRole("textbox", { name: "Editor for src/app/main.ts", exact: true })
  await expect(editor).toContainText("Hello workbench")
  const tabRow = (await page.getByRole("tablist", { name: "Open tabs", exact: true }).filter({ visible: true }).locator("..").boundingBox())!
  const breadcrumbs = page.getByRole("navigation", { name: "Editor breadcrumbs", exact: true })
  let editorTop = tabRow.y + tabRow.height
  if (!phone) {
    await expect(breadcrumbs).toBeVisible()
    const crumbs = (await breadcrumbs.boundingBox())!
    expect(crumbs.y, "the breadcrumbs start under the tab row").toBeCloseTo(editorTop, 0)
    editorTop = crumbs.y + crumbs.height
  }
  expect((await editor.boundingBox())!.y, "the editor starts under the tab row and breadcrumbs, with no toolbar between").toBeCloseTo(editorTop, 0)
  await expect(page.getByRole("button", { name: "Save", exact: true })).toHaveCount(0)
  await editor.press("Control+a")
  await page.keyboard.type(EDITED.trimEnd())
  await editor.press("Enter")
  await expect(page.getByRole("button", { name: "Save", exact: true }).filter({ visible: true })).toBeEnabled()
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-workbench-unsaved.png`), animations: "disabled" })
  await editor.press("Control+s")
  await expect.poll(() => readFile(join(root, "src", "app", "main.ts"), "utf8"), { timeout: DISK_TIMEOUT }).toBe(EDITED)
  await expect(page.getByLabel("Unsaved changes", { exact: true })).not.toBeVisible()
  await writeFile(join(root, "src", "app", "main.ts"), EXTERNAL)
  await expect(editor).toContainText("Changed by the agent")
  await watchers.at(-1)!.close()
  await writeFile(join(root, "src", "app", "main.ts"), ORIGINAL)
  await expect(editor).toContainText("Hello workbench")
  await editor.press("Control+a")
  await page.keyboard.type(EDITED.trimEnd())
  await editor.press("Enter")
  await writeFile(join(root, "src", "app", "main.ts"), EXTERNAL)
  await expect(page.getByText("The file changed on disk. Your unsaved edits have been kept.", { exact: true })).toBeVisible()
  await editor.press("Control+s")
  await expect(page.getByText("Save conflict. The file changed on disk. Your edits are safe in this tab.", { exact: true })).toBeVisible()
  await expect(editor).toContainText("Edited in the browser")
  await page.getByRole("button", { name: "Compare", exact: true }).click()
  const diff = page.getByLabel("Diff for src/app/main.ts", { exact: true })
  await expect(diff).toContainText("Changed by the agent")
  await expect(diff).toContainText("Edited in the browser")
  await page.getByRole("button", { name: "Back to editor", exact: true }).click()
  await page.getByRole("button", { name: "Overwrite", exact: true }).click()
  await page.getByRole("dialog", { name: "Overwrite disk contents?" }).getByRole("button", { name: "Overwrite", exact: true }).click()
  await expect.poll(() => readFile(join(root, "src", "app", "main.ts"), "utf8"), { timeout: DISK_TIMEOUT }).toBe(EDITED)
  await expect(page.getByRole("dialog")).not.toBeVisible()
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-workbench-editor.png`), animations: "disabled" })
  if (phone) {
    await page.setViewportSize({ width: 390, height: 500 })
    await editor.focus()
    const bounds = (await editor.boundingBox())!
    expect(bounds.y).toBeLessThan(500)
    expect(await editor.evaluate(element => getComputedStyle(element).fontSize)).toBe("16px")
    const bottomBar = page.getByRole("navigation", { name: "Workspace", exact: true })
    await expect(bottomBar, "a focused editor above the keyboard hides the bottom bar").toBeHidden()
    await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, "phone-editor-keyboard.png"), animations: "disabled" })
    await editor.blur()
    await expect(bottomBar).toBeVisible()
    await page.setViewportSize({ width: 390, height: 844 })
  }
  await page.keyboard.press("Control+p")
  await page.getByRole("textbox", { name: "File name", exact: true }).fill("README")
  await expect(page.getByRole("button", { name: "README.md", exact: true })).toBeVisible()
  await page.getByRole("textbox", { name: "File name", exact: true }).press("Enter")
  await expect(page.getByRole("heading", { name: "Workbench fixture", exact: true })).toBeVisible()
  const markdown = page.getByRole("article", { name: "Markdown preview", exact: true })
  await expect(markdown.locator("h1")).toHaveCSS("font-size", "28px")
  await expect(markdown.locator("p")).toHaveCSS("font-size", "14px")
  await expect(markdown.locator(".markdown > ul:not(.contains-task-list)")).toHaveCSS("list-style-type", "disc")
  await expect(markdown.locator("ul ul")).toHaveCSS("list-style-type", "circle")
  await expect(markdown.getByRole("checkbox", { name: DOING_LABEL, exact: true })).toHaveJSProperty("indeterminate", true)
  await expect(markdown.locator("li").filter({ has: page.getByRole("checkbox", { name: CANCELLED_LABEL, exact: true }) })).toHaveCSS("text-decoration-line", "line-through")
  await page.getByTestId("center-pane").getByRole("radio", { name: "Source", exact: true }).click()
  await expect(page.getByRole("textbox", { name: "Editor for README.md", exact: true })).toBeVisible()
  await page.getByTestId("center-pane").getByRole("radio", { name: "Preview", exact: true }).click()
  await expect(page.getByRole("heading", { name: "Workbench fixture", exact: true })).toBeVisible()
  await page.keyboard.press("Control+Shift+f")
  await page.getByRole("textbox", { name: "Search query", exact: true }).fill("Edited in the browser")
  await expect(page.getByRole("status").filter({ hasText: "Search complete" })).toBeVisible()
  await page.getByLabel("Search results", { exact: true }).getByRole("button").click()
  await expect(editor).toBeVisible()
  await page.getByRole("navigation", { name: info.project.name === "desktop" ? "Right panel" : "Workspace", exact: true }).getByRole("button", { name: "Changes", exact: true }).click()
  const changes = page.getByRole("region", { name: "Changes", exact: true })
  await expect(changes.getByRole("button", { name: "Stage src/app/main.ts", exact: true })).toBeVisible()
  await changes.getByRole("button", { name: "Stage src/app/main.ts", exact: true }).click()
  const staged = page.getByRole("region", { name: "Staged Changes", exact: true })
  await expect(staged.getByRole("button", { name: "Unstage src/app/main.ts", exact: true })).toBeVisible()
  await staged.getByRole("button", { name: "Git status M src/app/main.ts", exact: true }).press("Space")
  await expect(changes.getByRole("button", { name: "Stage src/app/main.ts", exact: true })).toBeVisible()
  await expect(page.locator("[data-row]:focus")).toHaveCount(1)
  await changes.getByRole("button", { name: "Git status M src/app/main.ts", exact: true }).press("Space")
  await expect(staged.getByRole("button", { name: "Unstage src/app/main.ts", exact: true })).toBeVisible()
  expect(await git("diff", "--cached", "--name-only")).toBe("src/app/main.ts")
  await page.getByRole("textbox", { name: "Commit message", exact: true }).fill(COMMIT_MESSAGE)
  await writeFile(join(root, ".git", "reject"), "reject")
  await page.getByRole("textbox", { name: "Commit message", exact: true }).press("Control+Enter")
  await expect(page.getByRole("alert").filter({ hasText: HOOK_REFUSAL })).toBeVisible()
  await rm(join(root, ".git", "reject"))
  await expect(page.getByRole("textbox", { name: "Commit message", exact: true })).toBeEnabled()
  await page.getByRole("textbox", { name: "Commit message", exact: true }).press("Control+Enter")
  await expect.poll(() => git("log", "-1", "--format=%s"), { timeout: DISK_TIMEOUT }).toBe(COMMIT_MESSAGE)
  expect((await readFile(join(root, ".git", "hook-runs"), "utf8")).trim().split("\n")).toEqual(["ran", "ran"])
  await expect(page.getByRole("textbox", { name: "Commit message", exact: true })).toHaveValue("")
  await writeFile(join(root, "src", "app", "main.ts"), EXTERNAL)
  await page.goto(`${session}?diff=src%2Fapp%2Fmain.ts`)
  await expect(page.getByTestId("diff-tab").filter({ hasText: "main.ts (diff)" })).toHaveAttribute("aria-selected", "true")
  await expect(diff).toContainText("Changed by the agent")
  const layout = page.getByRole("radiogroup", { name: "Diff layout", exact: true })
  const split = layout.getByRole("radio", { name: "Split", exact: true })
  const unified = layout.getByRole("radio", { name: "Unified", exact: true })
  if (info.project.name === "desktop") {
    await expect(diff).toHaveAttribute("data-layout", "unified")
    await expect(unified).toHaveAttribute("aria-checked", "true")
    await expect(split).toBeDisabled()
    await expect(split).toHaveAttribute("title", TOO_NARROW)
    await page.getByRole("button", { name: "Close panel", exact: true }).click()
    await expect(diff).toHaveAttribute("data-layout", "split")
    await expect(split).toHaveAttribute("aria-checked", "true")
    await unified.click()
    await expect(diff).toHaveAttribute("data-layout", "unified")
    await split.click()
    await expect(diff).toHaveAttribute("data-layout", "split")
    const sides = diff.locator("[data-panel]")
    const widths = async () => Promise.all([0, 1].map(async index => (await sides.nth(index).boundingBox())!.width))
    const handle = diff.getByRole("separator", { name: "Resize diff sides", exact: true })
    const grip = (await handle.boundingBox())!
    await page.mouse.move(grip.x + grip.width / 2, grip.y + HANDLE_GRAB)
    await page.mouse.down()
    await page.mouse.move(grip.x + grip.width / 2 - SIDES_DRAG, grip.y + HANDLE_GRAB, { steps: 5 })
    await page.mouse.up()
    const [dragged] = await widths()
    expect(dragged).toBeLessThan((await widths())[1] - SIDES_DRAG)
    await unified.click()
    await split.click()
    await expect.poll(async () => Math.abs((await widths())[0] - dragged)).toBeLessThan(WIDTH_TOLERANCE)
    await handle.focus()
    await page.keyboard.press("ArrowRight")
    await expect.poll(async () => (await widths())[0]).toBeGreaterThan(dragged)
    const moved = (await handle.boundingBox())!
    await page.mouse.dblclick(moved.x + moved.width / 2, moved.y + HANDLE_GRAB)
    await expect.poll(async () => { const [before, after] = await widths(); return Math.abs(before - after) }).toBeLessThan(WIDTH_TOLERANCE)
    expect(await dragSelects(page, diff.getByRole("textbox", { name: "After src/app/main.ts", exact: true }))).toBe(true)
  } else await expect(layout).not.toBeVisible()
  await chooseTheme(page, "Dark")
  await expect(diff.locator(".dv-line-added").first()).toBeVisible()
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-workbench-diff.png`), animations: "disabled" })
  if (!phone) {
    await writeFile(join(root, UNTRACKED), EDITED)
    await page.goto(`${session}?diff=${encodeURIComponent(UNTRACKED)}`)
    const added = page.getByRole("region", { name: `Diff for ${UNTRACKED}`, exact: true }).getByRole("textbox", { name: `After ${UNTRACKED}`, exact: true })
    await expect(added).toContainText("Edited in the browser")
    await expect(added.locator(".cm-line"), "the editable side, which replaces the read-only one, keeps the line after the final break").toHaveCount(2)
    expect(await dragSelects(page, added)).toBe(true)
    await rm(join(root, UNTRACKED))
  }
  await page.goto(`${session}?panel=changes`)
  await changes.getByRole("button", { name: "Discard src/app/main.ts", exact: true }).click()
  await page.getByRole("dialog", { name: "Discard changes from disk?", exact: true }).getByRole("button", { name: "Discard", exact: true }).click()
  await expect.poll(() => readFile(join(root, "src", "app", "main.ts"), "utf8"), { timeout: DISK_TIMEOUT }).toBe(EDITED)
  await expect(page.getByRole("dialog")).not.toBeVisible()
  await page.goto(`${session}?panel=files&file=long.ts:50`)
  const longEditor = page.getByRole("textbox", { name: "Editor for long.ts", exact: true })
  await expect(longEditor.locator(".cm-activeLine")).toContainText("line50")
  const longView = page.locator(".cm-editor", { has: longEditor })
  const minimap = longView.locator(".cm-minimap")
  if (phone) await expect(minimap).not.toBeVisible()
  else {
    const scroller = longView.locator(".cm-scroller")
    const scrollTop = () => scroller.evaluate(element => element.scrollTop)
    const centerLine = () => scroller.evaluate(element => {
      const bounds = element.getBoundingClientRect()
      return document.elementFromPoint(bounds.left + bounds.width / 2, bounds.top + bounds.height / 2)?.closest(".cm-line")?.textContent ?? ""
    })
    await expect(minimap).toBeVisible()
    await expect(minimap.locator(".cm-minimap-slider")).toHaveCSS("opacity", "1")
    const map = (await minimap.boundingBox())!
    await minimap.click({ position: { x: map.width / 2, y: map.height - 4 } })
    await expect.poll(centerLine).toMatch(/^export const line3\d\d = /)
    const slider = (await minimap.locator(".cm-minimap-slider").boundingBox())!
    await page.mouse.move(slider.x + slider.width / 2, slider.y + slider.height / 2)
    await page.mouse.down()
    await page.mouse.move(slider.x + slider.width / 2, map.y - slider.height, { steps: 5 })
    await page.mouse.up()
    await expect.poll(scrollTop).toBe(0)
    await expect(longEditor.locator(".cm-activeLine")).toContainText("line50")
    await page.mouse.move(map.x + map.width / 2, map.y + map.height - 4)
    await page.mouse.down()
    await expect.poll(centerLine).toMatch(/^export const line3\d\d = /)
    await page.mouse.move(map.x + map.width / 2, map.y - map.height, { steps: 5 })
    await page.mouse.up()
    await expect.poll(scrollTop).toBe(0)
    const box = (await minimap.locator(".cm-minimap-slider").boundingBox())!
    await page.mouse.click(box.x + box.width / 2, box.y + box.height - 2)
    await expect.poll(scrollTop).toBeGreaterThan(0)
    await expect(longEditor.locator(".cm-activeLine")).toContainText("line50")
    await page.mouse.move(map.x + map.width / 2, map.y + map.height / 2)
    await page.mouse.wheel(0, map.height)
    await expect.poll(scrollTop).toBeGreaterThan(0)
    await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-workbench-minimap.png`), animations: "disabled" })
    const minimapItem = async () => {
      await page.getByRole("button", { name: "Tab actions", exact: true }).click()
      return page.getByRole("menuitemcheckbox", { name: "Minimap", exact: true })
    }
    const shown = await minimapItem()
    await expect(shown).toHaveAttribute("aria-checked", "true")
    await shown.click()
    await expect(minimap).toHaveCount(0)
    await page.reload()
    await expect(longEditor).toBeVisible()
    await expect(minimap).toHaveCount(0)
    const hidden = await minimapItem()
    await expect(hidden).toHaveAttribute("aria-checked", "false")
    await hidden.click()
    await expect(minimap).toBeVisible()
  }
  await page.goto(`${session}?panel=files&file=sticky.rs:100`)
  const stickyEditor = page.getByRole("textbox", { name: "Editor for sticky.rs", exact: true })
  await expect(stickyEditor.locator(".cm-activeLine")).toContainText("work(77)")
  const stickyView = page.locator(".cm-editor", { has: stickyEditor })
  const band = stickyView.locator(".cm-sticky-band")
  const pinned = band.locator(".cm-sticky-text")
  await expect(pinned).toHaveText(STICKY_HEADERS)
  await expect(pinned.first().locator("span[class]").first()).toHaveText("mod")
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-workbench-sticky.png`), animations: "disabled" })
  const stickyScroller = stickyView.locator(".cm-scroller")
  const belowBand = () => stickyView.evaluate(view => {
    const line = view.querySelector(".cm-activeLine")!.getBoundingClientRect()
    const pinnedBand = view.querySelector(".cm-sticky-band")!
    const bottom = pinnedBand.hasAttribute("hidden") ? view.querySelector(".cm-scroller")!.getBoundingClientRect().top : pinnedBand.getBoundingClientRect().bottom
    return line.top >= bottom - 1
  })
  await pinned.nth(1).click()
  await expect(stickyEditor.locator(".cm-activeLine")).toHaveText(STICKY_HEADERS[1])
  await expect(pinned).toHaveText(STICKY_HEADERS.slice(0, 1))
  await expect.poll(belowBand).toBe(true)
  await page.goto(`${session}?panel=files&file=sticky.rs:100`)
  await expect(pinned).toHaveText(STICKY_HEADERS)
  await pinned.nth(2).click()
  await expect(stickyEditor.locator(".cm-activeLine")).toHaveText(STICKY_HEADERS[2])
  await expect(pinned).toHaveText(STICKY_HEADERS.slice(0, 2))
  await page.keyboard.press("ArrowUp")
  await expect(stickyEditor.locator(".cm-activeLine")).toHaveText(`// thing ${STICKY_GAP_LINES}`)
  await expect.poll(belowBand).toBe(true)
  if (!phone) {
    const before = await stickyScroller.evaluate(element => element.scrollTop)
    const pinnedBox = (await band.boundingBox())!
    await page.mouse.move(pinnedBox.x + pinnedBox.width / 2, pinnedBox.y + pinnedBox.height / 2)
    await page.mouse.wheel(0, pinnedBox.height * 4)
    await expect.poll(() => stickyScroller.evaluate(element => element.scrollTop)).toBeGreaterThan(before)
  }
  await showFiles()
  await tree.getByRole("treeitem", { name: "image.bin", exact: true }).click()
  await expect(page.getByRole("heading", { name: "Binary or non-UTF-8 file", exact: true })).toBeVisible()
  await showFiles()
  await page.getByRole("button", { name: "New or upload", exact: true }).click()
  await expect(page.getByRole("menuitem", { name: "Refresh", exact: true })).toHaveCount(0)
  await page.getByRole("menuitem", { name: "New file…", exact: true }).click()
  await page.getByRole("textbox", { name: "Path relative to worktree", exact: true }).fill("notes.txt")
  await page.getByRole("button", { name: "Create", exact: true }).click()
  await expect(page.getByRole("textbox", { name: "Editor for notes.txt", exact: true })).toBeVisible()
  await showFiles()
  await page.getByRole("button", { name: "Actions for notes.txt", exact: true }).click()
  await page.getByRole("menuitem", { name: "Rename…", exact: true }).click()
  await page.getByRole("textbox", { name: "Path relative to worktree", exact: true }).fill("renamed.txt")
  await page.getByRole("dialog", { name: "Rename", exact: true }).locator('button[type="submit"]').click()
  await expect(tree.getByRole("treeitem", { name: "renamed.txt Git status U", exact: true })).toBeVisible()
  await page.getByRole("button", { name: "Undo", exact: true }).click()
  await expect(page.getByRole("button", { name: "Actions for notes.txt", exact: true })).toBeVisible()
  await tree.getByRole("treeitem", { name: /^notes\.txt/ }).click({ button: "right" })
  const addTo = page.getByRole("menuitem", { name: /^Add to session/ })
  await expect(addTo).toHaveCSS("cursor", "pointer")
  if (!phone) {
    await addTo.hover()
    await expect(addTo).toHaveAttribute("data-highlighted", "")
  }
  await addTo.click()
  await page.locator('[role="menuitem"][data-session-id]').first().click()
  await expect(page.getByTestId("attachment-chip")).toContainText("notes.txt")
  await showFiles()
  for (const row of await tree.getByRole("treeitem").all()) expect((await row.boundingBox())!.height).toBe(phone ? TOUCH_ROW_HEIGHT : TREE_ROW_HEIGHT)
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-workbench-tree.png`), animations: "disabled" })
  await page.getByRole("button", { name: "Actions for notes.txt", exact: true }).click()
  await page.getByRole("menuitem", { name: "Delete…", exact: true }).click()
  await page.getByRole("dialog", { name: "Delete from disk?", exact: true }).getByRole("button", { name: "Delete", exact: true }).click()
  await expect(page.getByRole("button", { name: "Actions for notes.txt", exact: true })).not.toBeVisible()
  await page.goto(`${session}?file=src%2Fapp%2Fmain.ts:1`)
  await editor.press("Control+a")
  await page.keyboard.type(DRAFT_AFTER_RESIZE)
  await page.setViewportSize(info.project.name === "desktop" ? { width: 390, height: 844 } : { width: 1440, height: 900 })
  if (!phone) await page.getByRole("navigation", { name: "Workspace", exact: true }).getByRole("button", { name: "Tabs", exact: true }).click()
  await expect(editor).toContainText(DRAFT_AFTER_RESIZE)
  await page.setViewportSize(info.project.name === "desktop" ? { width: 1440, height: 900 } : { width: 390, height: 844 })
  await expect(editor).toContainText(DRAFT_AFTER_RESIZE)
  await page.getByRole("button", { name: "Close main.ts", exact: true }).click()
  await page.getByRole("dialog", { name: "Save changes to src/app/main.ts?", exact: true }).getByRole("button", { name: "Don't save", exact: true }).click()
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true)
  expect(external).toEqual([])
  expect(errors).toEqual([])
})
