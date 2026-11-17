import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { appAction } from "./menus"
import { startSession } from "./actions"

const FILE = "main.rs"
const SOURCE = "fn total() -> i32 { 1 }\n\nfn main() {\n    let value = total();\n}\n"
const BROKEN = SOURCE.replace("total();", "total()")
const OTHER = "fn other() {\n    let another = 1\n}\n"
const exec = promisify(execFile)

async function setup(page: Page, name: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, name)
  await mkdir(root, { recursive: true })
  await writeFile(join(root, FILE), BROKEN)
  await writeFile(join(root, "other.rs"), OTHER)
  await writeFile(join(root, "notes.txt"), "A plain text file.\n")
  await exec("git", ["init", "-b", name], { cwd: root, env: runtime.env })
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, root)
  await page.goto(`${new URL(page.url()).pathname}?file=${FILE}`)
  const editor = page.getByRole("textbox", { name: `Editor for ${FILE}`, exact: true })
  await expect(editor).toContainText("fn main")
  await expect(page.getByRole("button", { name: /^Problems, .*Ready$/ })).toBeVisible()
  return { root, editor }
}

test("Problems filters, Enter, F8 and disk edits keep diagnostics current", async ({ page }, info) => {
  const phone = info.project.name === "phone"
  const { root, editor } = await setup(page, `problems-${info.project.name}`)
  await editor.press("Control+Home")
  await editor.press("F8")
  await expect(editor.locator(".cm-activeLine")).toContainText("let value")
  await editor.press("F8")
  const other = page.getByRole("textbox", { name: "Editor for other.rs", exact: true })
  await expect(other).toBeVisible()
  await other.press("Shift+F8")
  await expect(editor).toBeVisible()
  if (phone) await page.getByRole("button", { name: /^Problems,/ }).click()
  else await editor.press("Control+Shift+m")
  const drawer = page.getByRole(phone ? "dialog" : "region", { name: "Problems", exact: true })
  await expect(drawer).toBeVisible()
  if (!phone) {
    await drawer.press("Control+Shift+m")
    await expect(drawer).toBeHidden()
    await expect(editor).toBeFocused()
    await editor.press("Control+Shift+m")
    await expect(drawer).toBeVisible()
    const resize = page.getByRole("separator", { name: "Resize Problems and editor" })
    await resize.focus()
    await resize.press("ArrowUp")
    const height = (await drawer.boundingBox())!.height
    await drawer.press("Escape")
    await expect(editor).toBeFocused()
    await editor.press("Control+Shift+M")
    await expect.poll(async () => Math.abs((await drawer.boundingBox())!.height - height)).toBeLessThan(2)
    await page.reload()
    await expect(page.getByRole("button", { name: /^Problems, .*Ready$/ })).toBeVisible()
    await page.getByRole("button", { name: /^Problems,/ }).click()
    await expect.poll(async () => Math.abs((await drawer.boundingBox())!.height - height)).toBeLessThan(2)
  }
  await drawer.getByRole("combobox", { name: "Problem scope" }).selectOption("active")
  const problem = drawer.getByRole("treeitem").filter({ hasText: "Syntax" })
  await expect(problem).toHaveCount(1)
  await drawer.getByRole("textbox", { name: "Filter problem paths" }).fill("absent")
  await expect(problem).toHaveCount(0)
  await drawer.getByRole("textbox", { name: "Filter problem paths" }).fill("")
  await drawer.getByRole("textbox", { name: "Filter problem text" }).fill("missing")
  await expect(problem).toHaveCount(1)
  await drawer.getByRole("button", { name: /^Error \(/ }).click()
  await expect(problem).toHaveCount(0)
  await drawer.getByRole("button", { name: /^Error \(/ }).click()
  const tree = drawer.getByRole("tree", { name: "Problems", exact: true })
  await tree.focus()
  await tree.press("ArrowDown")
  await tree.press("Enter")
  await expect(editor.locator(".cm-activeLine")).toContainText("let value")
  if (phone) {
    await expect(drawer).toBeHidden()
    await page.getByRole("button", { name: /^Problems,/ }).click()
    await drawer.getByRole("combobox", { name: "Problem scope" }).selectOption("active")
  }
  await writeFile(join(root, FILE), SOURCE)
  await expect(problem).toHaveCount(0)
  await drawer.press("Escape")
  await expect(drawer).toBeHidden()
  await expect(editor).toContainText("total();")
  const call = editor.locator(".cm-line").filter({ hasText: "let value" })
  await call.click()
  await editor.press("End")
  await editor.press("Backspace")
  await page.getByRole("button", { name: /^Problems,/ }).click()
  await drawer.getByRole("combobox", { name: "Problem scope" }).selectOption("active")
  await expect(problem).toHaveCount(1)
  await drawer.press("Escape")
  await call.click()
  await editor.press("End")
  await page.keyboard.type(";")
  await page.getByRole("button", { name: /^Problems,/ }).click()
  await drawer.getByRole("combobox", { name: "Problem scope" }).selectOption("active")
  await expect(problem).toHaveCount(0)
})

test("Problems copy as Markdown for one problem, one file and the shown list", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "one viewport covers the clipboard")
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"])
  const { root, editor } = await setup(page, "copy-problems")
  const clipboard = () => page.evaluate(() => navigator.clipboard.readText())
  await editor.press("Control+Shift+m")
  const drawer = page.getByRole("region", { name: "Problems", exact: true })
  const problem = drawer.getByRole("treeitem").filter({ hasText: "Syntax" })
  await expect(problem).toHaveCount(2)
  const mainProblem = "- main.rs:4:24: error (syntax/missing): missing `;`"
  const otherProblem = "- other.rs:2:20: error (syntax/missing): missing `;`"

  await problem.first().click({ button: "right" })
  await page.getByRole("menuitem", { name: "Copy problem", exact: true }).click()
  await expect.poll(clipboard).toContain(mainProblem)
  const single = await clipboard()
  expect(single).toContain(`## Syntax problems in \`${root}\``)
  expect(single).toContain("1 problem in 1 file.")
  expect(single).toContain(`  4 |     let value = total()\n    | ${" ".repeat("    let value = total()".length)}^\n`)
  expect(single).toContain("Checked from the file on disk.")
  expect(single).not.toContain("other.rs")

  await drawer.getByRole("treeitem", { name: "other.rs (1)", exact: true }).click({ button: "right" })
  await page.getByRole("menuitem", { name: "Copy problems in other.rs", exact: true }).click()
  await expect.poll(clipboard).toContain(otherProblem)
  expect(await clipboard()).not.toContain("main.rs")

  await drawer.getByRole("button", { name: "Copy all problems", exact: true }).click()
  await expect.poll(clipboard).toContain("2 problems in 2 files.")
  expect(await clipboard()).toContain(otherProblem)

  await drawer.getByRole("textbox", { name: "Filter problem paths" }).fill("other")
  await drawer.getByRole("button", { name: "Copy shown problems", exact: true }).click()
  await expect.poll(clipboard).toContain("1 of 2 problems (filtered) in 1 file.")

  await drawer.getByRole("textbox", { name: "Filter problem paths" }).fill("")
  const tree = drawer.getByRole("tree", { name: "Problems", exact: true })
  await tree.focus()
  await tree.press("Home")
  await tree.press("ArrowDown")
  await page.evaluate(() => navigator.clipboard.writeText(""))
  await tree.press("Control+c")
  await expect.poll(clipboard).toBe(single)
})

test("references, outline, symbol palette and coverage work on desktop and phone", async ({ page }, info) => {
  const phone = info.project.name === "phone"
  const { root, editor } = await setup(page, `symbols-${info.project.name}`)
  await writeFile(join(root, FILE), SOURCE)
  await expect(editor).toContainText("total();")
  await page.getByRole("button", { name: "Code intelligence details", exact: true }).click()
  await expect(page.getByText(/indexed · .*skipped · .*truncated/)).toBeVisible()
  await expect(page.getByText("Syntax checks and approximate, name-based navigation. No type checking.")).toBeVisible()
  await page.keyboard.press("Escape")
  for (const prefix of ["@", "#"]) {
    await appAction(page, "Search everything")
    const palette = page.getByRole("dialog", { name: "Go to anything", exact: true })
    await palette.getByRole("combobox").fill(`${prefix}total`)
    await expect(palette.getByRole("option").filter({ hasText: "total" })).toHaveCount(1)
    await palette.getByRole("combobox").press("Enter")
    await expect(editor.locator(".cm-activeLine")).toContainText("fn total")
  }
  await editor.press("Shift+F12")
  const peek = page.getByRole(phone ? "dialog" : "region", { name: "References", exact: true })
  await expect(peek).toBeVisible()
  await expect(peek.getByRole("treeitem").filter({ hasText: "let value" })).toHaveCount(1)
  await expect(peek).toContainText(/Approximate|Name-only/i)
  await peek.getByRole("button", { name: "Next reference", exact: true }).click()
  await expect(editor.locator(".cm-activeLine")).toContainText("let value")
  if (!phone) await peek.press("Escape")
  if (phone) await page.getByRole("navigation", { name: "Workspace", exact: true }).getByRole("button", { name: "Files", exact: true }).click()
  else if (!await page.getByRole("button", { name: "Outline", exact: true }).isVisible()) await page.getByRole("button", { name: "Open right panel", exact: true }).click()
  await page.getByRole("button", { name: "Outline", exact: true }).click()
  await page.getByRole("textbox", { name: "Filter outline" }).fill("total")
  await page.getByRole("button", { name: "total function", exact: true }).click()
  await expect(editor.locator(".cm-activeLine")).toContainText("fn total")
  if (!phone) await expect(page.getByRole("navigation", { name: "Editor breadcrumbs" })).toContainText("total")
  if (!phone) {
    await editor.press("Control+k")
    await editor.press("Control+i")
    const hover = page.locator(".cm-intel-tooltip")
    await hover.getByRole("button", { name: "Count references" }).click()
    await hover.getByRole("button", { name: /references \(approximate\)/ }).click()
    await expect(peek).toBeVisible()
    await expect(peek.getByRole("treeitem").filter({ hasText: "let value" })).toHaveCount(1)
  }
})

test("unsupported text stays connected and disabling intelligence is explicit", async ({ page }, info) => {
  const phone = info.project.name === "phone"
  await setup(page, `unsupported-${info.project.name}`)
  await page.goto(`${new URL(page.url()).pathname}?file=notes.txt`)
  await expect(page.getByRole("textbox", { name: "Editor for notes.txt", exact: true })).toBeVisible()
  await expect(page.getByRole("button", { name: /^Problems, .*Unsupported$/ })).toBeVisible()
  await page.getByRole("button", { name: /^Problems,/ }).click()
  const drawer = page.getByRole(phone ? "dialog" : "region", { name: "Problems", exact: true })
  await drawer.getByRole("combobox", { name: "Problem scope" }).selectOption("active")
  await expect(drawer.getByText("Unsupported language", { exact: true })).toBeVisible()
  await drawer.press("Escape")
  await page.getByRole("button", { name: "Code intelligence details", exact: true }).click()
  await page.getByRole("checkbox", { name: "Code intelligence", exact: true }).uncheck()
  await page.keyboard.press("Escape")
  await expect(page.getByRole("button", { name: /^Problems, .*Disabled$/ })).toBeVisible()
  await page.getByRole("button", { name: /^Problems,/ }).click()
  await expect(drawer.getByText("Disabled", { exact: true })).toBeVisible()
})

test("long Problems lists render a bounded window and End reveals the final problem", async ({ page }, info) => {
  const phone = info.project.name === "phone"
  const { root } = await setup(page, `virtual-problems-${info.project.name}`)
  await Promise.all(Array.from({ length: 40 }, (_, index) => writeFile(join(root, `z${String(index).padStart(3, "0")}.rs`), OTHER)))
  await page.getByRole("button", { name: /^Problems,/ }).click()
  const drawer = page.getByRole(phone ? "dialog" : "region", { name: "Problems", exact: true })
  await expect(drawer.getByText(/^42 problems/)).toBeVisible()
  const tree = drawer.getByRole("tree", { name: "Problems", exact: true })
  await expect.poll(() => tree.getByRole("treeitem").count()).toBeLessThan(64)
  await tree.focus()
  await tree.press("End")
  await expect(tree.getByRole("treeitem", { selected: true })).toContainText("Syntax")
  await tree.press("Enter")
  await expect(page.getByRole("textbox", { name: "Editor for z039.rs", exact: true })).toBeVisible()
})
