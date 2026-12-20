import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { chooseTab, expectTabCount, openNewTab } from "./tabs"
import { startSession } from "./actions"

const CREATE = "Create"
const MARKDOWN = "notes.md"
/** What each kind of file the New menu makes is called here, newest last. */
const CREATED = [["new-markdown", MARKDOWN], ["new-sheet", "budget.xlsx"], ["new-drawing", "sketch.excalidraw"]] as const
const TAKEN = `A file named ${MARKDOWN} is already there. Pick another name.`
const ZIP_MAGIC = "PK"
const LETTER_TEMPLATE = "letter"
const LETTER = "letter.typ"
const DATA_BLOCK = "#let data = ("
const COMPILE_TIMEOUT = 60_000

const UNTITLED = "Untitled-1"
const FOLDER = "notes/new"
const SAVED = "untitled-1.rs"
const SCRIPT = "#!/usr/bin/env python3\nprint('hello')\n"
const RUST = "fn main() {}\n"
const REPLACEMENT = "fn replaced() {}\n"
const DRAFTS_KEY = "caudra-untitled"
/** Long enough for the server's classifier, with nothing at its start that names the language. */
const UNMARKED_PYTHON = `import json
from pathlib import Path


class Inventory:
    def __init__(self, path):
        self.path = Path(path)
        self.items = {}

    def load(self):
        with self.path.open() as handle:
            self.items = json.load(handle)
        return self

    def total(self):
        return sum(item["count"] * item["price"] for item in self.items.values())

    def missing(self):
        return [name for name, item in self.items.items() if item["count"] == 0]


def main(path):
    inventory = Inventory(path).load()
    print(f"total: {inventory.total():.2f}")
    for name in inventory.missing():
        print(f"out of stock: {name}")
    return inventory
`
const exec = promisify(execFile)

async function startIn(page: Page, name: string): Promise<string> {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, name)
  await mkdir(root, { recursive: true })
  await writeFile(join(root, "README.md"), "# New files\n")
  await exec("git", ["init", "-b", name], { cwd: root, env: runtime.env })
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, root)
  return root
}

const editor = (page: Page) => page.getByRole("textbox", { name: `Editor for ${UNTITLED}`, exact: true })
const languageButton = (page: Page) => page.getByTestId("language-button").filter({ visible: true })

/** Opens a new file and types into it. A phone keeps its keyboard down until the editor is tapped. */
async function newFile(page: Page, phone: boolean) {
  await openNewTab(page, "new-file")
  if (phone) {
    await expect(editor(page)).toBeVisible()
    await expect(editor(page)).not.toBeFocused()
    await editor(page).tap()
  }
  await expect(editor(page)).toBeFocused()
}

async function saveAs(page: Page) {
  await page.getByRole("button", { name: "Save…", exact: true }).filter({ visible: true }).click()
  const dialog = page.getByTestId("save-as")
  await dialog.getByRole("combobox", { name: "Folder path" }).fill(FOLDER)
  await expect(dialog.getByRole("textbox", { name: "File name" })).toHaveValue(SAVED)
  return dialog
}

test("a new file detects its language, keeps its text through a reload, and saves where it is told", async ({ page }, info) => {
  const root = await startIn(page, `new-file-${info.project.name}`)
  const phone = info.project.name === "phone"
  await newFile(page, phone)
  await expect(page.getByRole("button", { name: "Select a language" })).toBeVisible()

  await page.keyboard.type(SCRIPT)
  await expect(languageButton(page)).toHaveText("Python")
  await page.reload()
  await expect(editor(page)).toContainText("print('hello')")

  await languageButton(page).click()
  await page.getByRole("combobox", { name: "Language" }).fill("Rust")
  await page.keyboard.press("Enter")
  await expect(languageButton(page)).toHaveText("Rust")
  await editor(page).click()
  await page.keyboard.press("ControlOrMeta+a")
  await page.keyboard.type(RUST)

  const dialog = await saveAs(page)
  await expect(dialog.getByTestId("save-as-path")).toHaveText(join(root, FOLDER, SAVED))
  await dialog.getByRole("button", { name: "Save", exact: true }).click()

  await expect(page.locator(`[data-testid="file-tab"][data-path="${FOLDER}/${SAVED}"]`)).toBeVisible()
  await expectTabCount(page, (scope) => scope.getByTestId("untitled-tab"), 0)
  expect(await readFile(join(root, FOLDER, SAVED), "utf8")).toBe(RUST)
  expect(await page.evaluate((key) => localStorage.getItem(key), DRAFTS_KEY)).toBeNull()

  await newFile(page, phone)
  await page.keyboard.type(REPLACEMENT)
  await languageButton(page).click()
  await page.getByRole("combobox", { name: "Language" }).fill("Rust")
  await page.keyboard.press("Enter")
  const replacing = await saveAs(page)
  await replacing.getByRole("button", { name: "Save", exact: true }).click()
  await expect(replacing.getByRole("heading", { name: `Replace ${SAVED}?` })).toBeVisible()
  await replacing.getByRole("button", { name: "Replace", exact: true }).click()
  await expectTabCount(page, (scope) => scope.getByTestId("untitled-tab"), 0)
  expect(await readFile(join(root, FOLDER, SAVED), "utf8")).toBe(REPLACEMENT)
  await page.getByRole("button", { name: `Close ${SAVED}` }).filter({ visible: true }).click()
})

test("the server names the language of long text whose start gives none away", async ({ page }, info) => {
  await startIn(page, `new-file-guess-${info.project.name}`)
  await newFile(page, info.project.name === "phone")
  await page.keyboard.insertText(UNMARKED_PYTHON)
  await expect(languageButton(page)).toHaveText("Python")
})

test("the New menu makes Markdown, spreadsheet and drawing files, never over one, and Home lists them newest first", async ({ page }, info) => {
  const root = await startIn(page, `new-file-kinds-${info.project.name}`)
  const dialog = page.getByTestId("save-as")
  const create = async (item: string, name: string) => {
    await openNewTab(page, item)
    const field = dialog.getByRole("textbox", { name: "File name" })
    await field.focus()
    await field.fill(name)
    await expect(dialog.getByTestId("save-as-path")).toHaveText(join(root, name))
    await dialog.getByRole("button", { name: CREATE, exact: true }).click()
  }
  for (const [item, name] of CREATED) {
    await create(item, name)
    await expect(dialog).toHaveCount(0)
    await expectTabCount(page, (scope) => scope.locator(`[data-testid="file-tab"][data-path="${name}"]`), 1)
    if (name === MARKDOWN) await expect(page.getByRole("textbox", { name: `Editor for ${MARKDOWN}`, exact: true })).toBeVisible()
  }
  expect(await readFile(join(root, MARKDOWN), "utf8")).toBe("")
  expect(JSON.parse(await readFile(join(root, "sketch.excalidraw"), "utf8")).type).toBe("excalidraw")
  expect((await readFile(join(root, "budget.xlsx"))).subarray(0, ZIP_MAGIC.length).toString()).toBe(ZIP_MAGIC)

  await writeFile(join(root, MARKDOWN), REPLACEMENT)
  await create("new-markdown", MARKDOWN)
  await expect(dialog.getByRole("alert")).toHaveText(TAKEN)
  await page.keyboard.press("Escape")
  await expect(dialog).toHaveCount(0)
  expect(await readFile(join(root, MARKDOWN), "utf8")).toBe(REPLACEMENT)

  await chooseTab(page, (scope) => scope.getByTestId("home-tab"))
  const recent = page.getByTestId("home-page").filter({ visible: true }).getByTestId("home-files")
  await expect(recent.getByTestId("home-summary")).toHaveText(`${CREATED.length} files`)
  await recent.locator("summary").click()
  await expect(recent).toHaveAttribute("open", "")
  const files = recent.getByTestId("home-file")
  await expect(files).toHaveCount(CREATED.length)
  expect(await files.evaluateAll((rows) => rows.map((row) => row.getAttribute("data-path")))).toEqual(CREATED.map(([, name]) => name).reverse())
})

test("New > Typst document starts a letter from its template, which opens and previews", async ({ page }, info) => {
  test.setTimeout(180_000)
  const root = await startIn(page, `new-document-${info.project.name}`)
  await openNewTab(page, "new-document")
  const dialog = page.getByTestId("save-as")
  const create = dialog.getByRole("button", { name: CREATE, exact: true })
  await expect(create).toBeDisabled()
  await dialog.getByRole("combobox", { name: "Worktree", exact: true }).selectOption({ label: `new-document-${info.project.name}` })

  await dialog.getByRole("radio", { name: LETTER_TEMPLATE, exact: true }).check()
  await expect(dialog.getByTestId("save-as-path")).toHaveText(join(root, LETTER))
  await create.click()

  await expect(dialog).toHaveCount(0)
  await expectTabCount(page, (scope) => scope.locator(`[data-testid="file-tab"][data-path="${LETTER}"]`), 1)
  const preview = page.getByRole("region", { name: "Typst preview", exact: true })
  await expect(preview.locator('canvas[aria-label="Page 1"]')).toHaveAttribute("data-ready", "true", { timeout: COMPILE_TIMEOUT })
  await expect(preview.getByRole("list", { name: "Typst problems", exact: true })).toHaveCount(0)
  expect(await readFile(join(root, LETTER), "utf8")).toContain(DATA_BLOCK)
})

test("Alt+N opens the New picker, and closing an untitled file with text asks to save it", async ({ page }, info) => {
  await startIn(page, `new-file-close-${info.project.name}`)
  await expect(page.getByRole("dialog")).toHaveCount(0)
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur())
  await page.keyboard.press("Alt+n")
  const picker = page.getByRole("dialog", { name: "New", exact: true })
  await expect(picker.getByTestId("new-chat")).toHaveAttribute("aria-selected", "true")
  await page.keyboard.press("ArrowDown")
  await expect(picker.getByTestId("new-terminal")).toHaveAttribute("aria-selected", "true")
  await expect(picker.getByTestId("home")).toHaveCount(0)
  await picker.getByLabel("Filter").fill("Text draft")
  await expect(picker.getByTestId("new-file")).toHaveAttribute("aria-selected", "true")
  await page.keyboard.press("Enter")
  if (info.project.name === "phone") await editor(page).tap()
  await expect(editor(page)).toBeFocused()

  await page.keyboard.type("draft")
  await page.getByRole("button", { name: `Close ${UNTITLED}` }).filter({ visible: true }).click()
  await expect(page.getByRole("heading", { name: `Save changes to ${UNTITLED}?` })).toBeVisible()
  await page.getByRole("button", { name: "Don't save", exact: true }).click()

  await expectTabCount(page, (scope) => scope.getByTestId("untitled-tab"), 0)
  expect(await page.evaluate((key) => localStorage.getItem(key), DRAFTS_KEY)).toBeNull()
})
