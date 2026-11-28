import { expect, test, type Locator } from "@playwright/test"
import { readFile } from "node:fs/promises"
import { join } from "node:path"

import { NOT_OPENED, OPEN_ANYWAY, READ_ONLY_COPY, RELOAD, SAVED, STOPPED } from "../src/media/sheet-words"
import { enter, expectSaved, inFiles, opened, SHEET, status, trap, WORKBOOK } from "./workbook"
import { workbook, type Cell } from "./xlsx"

/** The browser the spec runs in, `chromium` unless `E2E_BROWSER` names `firefox`. Firefox takes
 * no phone, so run it with `--project=desktop`. */
const BROWSER = process.env.E2E_BROWSER === "firefox" ? "firefox" : "chromium"
/** Terms of a sum past what the browser's engine takes: the most the server's own engine reads. */
const PAST_THE_ENGINE = 4_095
/** Terms of a sum a person types, past what the viewer hands its engine. */
const TYPED_TERMS = 1_200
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
/** Formulas the engine takes as typed but not once IronCalc parses them again as it wrote them back:
 * without their parentheses, and with `_xlpm.LET` read as LET. */
const TRAPS = [`=1${"+((((1+1)+1)+1)+1)".repeat(385)}`, "=_xlpm.LET(f,LAMBDA(n,IF(n=0,0,1+f(n-1))),f(200))", `=${ONES(TYPED_TERMS)}`]
const WITHIN = ["=1+(1+1)", "=LET(f,LAMBDA(n,n+1),f(2))", "=MAP(A1:A3,LAMBDA(n,n*2))"]
/** Each call of the model that the viewer checks the formula of. */
const GATED_INPUTS = [
  "setUserInput",
  "setUserArrayFormula",
  "pasteFromClipboard",
  "pasteCsvText",
  "setCellLink",
  "newDefinedName",
  "updateDefinedName",
  "addConditionalFormatting",
  "updateConditionalFormatting",
] as const
/** What a call answers that leaves the engine running: it went through, or threw a plain error. */
const SURVIVED = new Set(["ok", "Error"])

/** Hands the model of the view in `viewer` the formula `formula` through `input`, then adds a sheet,
 * renames it, adds a defined name and deletes the sheet again, and answers what each of those calls
 * threw, `ok` for none.
 * The view's own calls reach the model through the viewer's checks, as IronCalc's do. */
async function reparsedAfter(viewer: Locator, input: (typeof GATED_INPUTS)[number], formula: string, index: number): Promise<string[]> {
  return viewer.locator(WORKBOOK).evaluate(
    (grid, { input, formula, index }) => {
      const fiberKey = Object.keys(grid).find((key) => key.startsWith("__reactFiber$"))!
      type Fiber = { memoizedProps?: { model?: Record<string, (...args: unknown[]) => unknown> }; return: Fiber | null }
      let fiber: Fiber | null = (grid as unknown as Record<string, Fiber>)[fiberKey]
      while (fiber !== null && !fiber.memoizedProps?.model) fiber = fiber.return
      const model = fiber!.memoizedProps!.model!
      const call = (method: string, ...args: unknown[]) => {
        try {
          model[method](...args)
          return "ok"
        } catch (error) {
          return (error as Error).constructor.name
        }
      }
      const row = index + 10
      const body = formula.slice(1)
      const rule = (text: string) => ({ type: "Formula", formula: text, format: {}, stop_if_true: false })
      const base = `BASE${index}`
      call("newDefinedName", base, null, "LAMBDA(n,n)")
      call("addConditionalFormatting", 0, "A1:A3", rule("A1>0"))
      const given = {
        setUserInput: () => call("setUserInput", 0, row, 2, formula),
        setUserArrayFormula: () => call("setUserArrayFormula", 0, row, 3, 1, 1, formula),
        pasteFromClipboard: () => {
          call("setSelectedCell", row, 4)
          return call("pasteFromClipboard", 0, [row, 4, row, 4], new Map([[row, new Map([[4, { text: formula, style: model.getCellStyle(0, row, 4) }]])]]), false)
        },
        pasteCsvText: () => call("pasteCsvText", { sheet: 0, row, column: 5, width: 1, height: 1 }, formula),
        setCellLink: () => call("setCellLink", 0, row, 6, { type: "External", target: "https://example.com" }, formula),
        newDefinedName: () => call("newDefinedName", `NEW${index}`, null, `LAMBDA(x,${body})`),
        updateDefinedName: () => call("updateDefinedName", base, null, base, null, `LAMBDA(x,${body})`),
        addConditionalFormatting: () => call("addConditionalFormatting", 0, `G${row}`, rule(body)),
        updateConditionalFormatting: () => call("updateConditionalFormatting", 0, 0, "A1:A3", rule(body)),
      }[input]()
      const sheets = (model.getWorksheetsProperties() as unknown[]).length
      return [
        given,
        call("newSheet"),
        call("renameSheet", sheets, `${input}${index}`),
        call("newDefinedName", `AFTER_${input}${index}`, null, "LAMBDA(n,n)"),
        call("evaluate"),
        call("getSelectedView"),
        call("deleteSheet", sheets),
      ]
    },
    { input, formula, index }
  )
}

test.use({ browserName: BROWSER, ...CHANNEL })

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

  test("after any formula the viewer hands its engine, a new sheet, a renamed sheet and a new name, which have IronCalc parse every formula again, leave the engine running", async ({ page }, info) => {
    test.skip(info.project.name === "phone", PHONE_READS)
    const errors: string[] = []
    page.on("pageerror", (error) => errors.push(error.message))
    const root = await opened(page, "reparsed", { "reparsed.xlsx": workbook(SHEET, VALUES) })
    const file = join(root, "reparsed.xlsx")
    const before = await readFile(file)
    const viewer = await inFiles(page, "reparsed.xlsx")
    await expect(status(viewer)).toHaveText(SAVED)

    const results: string[] = []
    for (const [index, formula] of [...TRAPS, ...WITHIN].entries())
      for (const input of GATED_INPUTS) results.push(...(await reparsedAfter(viewer, input, formula, index)))
    expect(results.filter((result) => !SURVIVED.has(result))).toEqual([])
    await expectSaved(file, before, "the view saves the formulas it took")
    await expect(status(viewer)).toHaveText(SAVED)
    expect(errors).toEqual([])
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
