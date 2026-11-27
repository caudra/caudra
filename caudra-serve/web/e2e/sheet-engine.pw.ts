import { expect, test, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { NOT_OPENED, OPEN_ANYWAY, READ_ONLY_COPY, RELOAD, SAVED, STOPPED } from "../src/media/sheet-words"
import { startSession } from "./actions"
import { enter, expectSaved, SHEET, status, WORKBOOK } from "./workbook"
import { workbook, type Cell } from "./xlsx"

/** The browser the spec runs in, `chromium` unless `E2E_BROWSER` names `firefox`. Firefox takes
 * no phone, so run it with `--project=desktop`. */
const BROWSER = process.env.E2E_BROWSER === "firefox" ? "firefox" : "chromium"
/** Terms of a sum past what the browser's engine takes: the most the server's own engine reads. */
const PAST_THE_ENGINE = 4_095
/** Terms of a sum a person types, past what the viewer hands its engine. */
const TYPED_TERMS = 1_200
/** A wasm address past any memory an engine of the page holds, which the spec points one view's
 * model at so the next call into it traps, as a formula that runs the engine out of stack does. */
const OUTSIDE_MEMORY = 0x7fff_fff0
const ONES = (terms: number) => Array.from({ length: terms }, () => "1").join("+")
const VALUES: Cell[] = [
  { at: "A1", value: 1 },
  { at: "A2", value: 2 },
  { at: "A3", value: 3 },
]
/** Playwright's chromium-headless-shell takes the renderer down on any wasm trap, so the spec runs
 * in full Chromium, which raises the trap in the page as a browser does. */
const CHANNEL = BROWSER === "chromium" ? { channel: "chromium" } : {}
const PHONE_READS = "a phone opens every workbook read-only"
const exec = promisify(execFile)

test.use({ browserName: BROWSER, ...CHANNEL })

/** A repository named `name` holding `books`, signed into, with a session in it. */
async function opened(page: Page, name: string, books: Record<string, Buffer>): Promise<string> {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, `${name}-${BROWSER}`)
  await mkdir(root, { recursive: true })
  for (const [path, bytes] of Object.entries(books)) await writeFile(join(root, path), bytes)
  await exec("git", ["init", "-b", "main"], { cwd: root, env: runtime.env })
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, root)
  return root
}

/** Loads the session's page with `path` in a Files tab, and answers its viewer. */
async function inFiles(page: Page, path: string): Promise<Locator> {
  await page.goto(`${new URL(page.url()).pathname}?file=${path}`)
  return page.getByTestId("center-pane").getByTestId("sheet-viewer").filter({ visible: true })
}

/** Points the model of the view IronCalc draws in `viewer` outside its engine's memory and calls
 * it, and answers what the call threw. */
async function trap(viewer: Locator): Promise<string> {
  return viewer.locator(WORKBOOK).evaluate((grid, outside) => {
    const fiberKey = Object.keys(grid).find((key) => key.startsWith("__reactFiber$"))!
    type Fiber = { memoizedProps?: { model?: Record<string, unknown> & { getSelectedView(): unknown } }; return: Fiber | null }
    let fiber: Fiber | null = (grid as unknown as Record<string, Fiber>)[fiberKey]
    while (fiber !== null && !fiber.memoizedProps?.model) fiber = fiber.return
    const model = fiber!.memoizedProps!.model!
    model.__wbg_ptr = outside
    try {
      model.getSelectedView()
      return "no trap"
    } catch (error) {
      return (error as Error).constructor.name
    }
  }, OUTSIDE_MEMORY)
}

test.describe(`the browser's spreadsheet engine in ${BROWSER}`, () => {
  const readOnly: [string, string, Buffer][] = [
    ["a sum past what the engine takes", "deep.xlsx", workbook(SHEET, [{ at: "A1", formula: ONES(PAST_THE_ENGINE) }])],
    ["a conditional format past what the engine takes", "formats.xlsx", workbook(SHEET, VALUES, { formats: { "A1:A3": `${ONES(PAST_THE_ENGINE)}>0` } })],
    ["a name that recurses", "recursion.xlsx", workbook(SHEET, [{ at: "A1", formula: "X(3)" }], { names: { X: "LAMBDA(n,IF(n=0,0,1+X(n-1)))" } })],
  ]
  for (const [book, path, bytes] of readOnly) {
    test(`a workbook with ${book} opens as a read-only copy that says why`, async ({ page }) => {
      const errors: string[] = []
      page.on("pageerror", (error) => errors.push(error.message))
      await opened(page, path.replace(".xlsx", ""), { [path]: bytes })

      const viewer = await inFiles(page, path)
      await expect(status(viewer)).toHaveText(READ_ONLY_COPY)
      await expect(viewer.getByTestId("sheet-read-only")).toBeVisible()
      await expect(viewer.locator(WORKBOOK)).toBeVisible()
      expect(errors).toEqual([])
    })
  }

  test("a formula typed past what the engine takes is refused, and the view goes on saving", async ({ page }, info) => {
    test.skip(info.project.name === "phone", PHONE_READS)
    const root = await opened(page, "typed", { "typed.xlsx": workbook(SHEET, VALUES) })
    const file = join(root, "typed.xlsx")
    const before = await readFile(file)

    const viewer = await inFiles(page, "typed.xlsx")
    await expect(status(viewer)).toHaveText(SAVED)
    await viewer.locator(WORKBOOK).focus()
    await page.keyboard.press("ArrowDown")
    await page.keyboard.press("ArrowDown")
    await page.keyboard.press("ArrowDown")
    await page.keyboard.type("=")
    await page.keyboard.insertText(ONES(TYPED_TERMS))
    await page.keyboard.press("Enter")
    await expect(viewer.getByTestId("sheet-formula-refused")).toBeVisible()
    await page.keyboard.press("Escape")

    await enter(viewer, "7")
    await expectSaved(file, before, "the view saves the edit after the refused formula")
    await expect(status(viewer)).toHaveText(SAVED)
  })

  test("a trap in one view's engine stops that view alone, another view edits and saves, and after a reload the trapped version waits for Open anyway", async ({ page }, info) => {
    test.skip(info.project.name === "phone", PHONE_READS)
    const root = await opened(page, "trapped", { "trapped.xlsx": workbook(SHEET, VALUES), "other.xlsx": workbook(SHEET, VALUES) })
    const other = join(root, "other.xlsx")
    const before = await readFile(other)
    const session = new URL(page.url()).pathname
    await page.goto(`${session}?panel=files`)
    const tree = page.getByRole("tree", { name: "Worktree files" })
    const row = (path: string) => tree.getByRole("treeitem", { name: new RegExp(`^${path.replace(".", "\\.")}( |$)`) })
    const fileTab = (path: string) => page.locator(`[data-testid="file-tab"][data-path="${path}"]`)
    const viewer = page.getByTestId("center-pane").getByTestId("sheet-viewer").filter({ visible: true })

    await row("other.xlsx").click()
    await fileTab("other.xlsx").dblclick()
    await expect(status(viewer)).toHaveText(SAVED)
    await row("trapped.xlsx").click()
    await expect(status(viewer)).toHaveText(SAVED)
    expect(await trap(viewer)).toBe("RuntimeError")
    await expect(status(viewer)).toHaveText(STOPPED)
    await expect(viewer.getByTestId("sheet-stopped").getByRole("button", { name: RELOAD, exact: true })).toBeVisible()

    await fileTab("other.xlsx").click()
    await expect(status(viewer)).toHaveText(SAVED)
    await enter(viewer, "7")
    await expectSaved(other, before, "the other view saves its edit")
    await expect(status(viewer)).toHaveText(SAVED)

    const trapped = await inFiles(page, "trapped.xlsx")
    await expect(status(trapped)).toHaveText(NOT_OPENED)
    await expect(trapped.locator(WORKBOOK)).toHaveCount(0)
    await trapped.getByRole("button", { name: OPEN_ANYWAY, exact: true }).click()
    await expect(status(trapped)).toHaveText(SAVED)
    await expect(trapped.locator(WORKBOOK)).toBeVisible()
  })
})
