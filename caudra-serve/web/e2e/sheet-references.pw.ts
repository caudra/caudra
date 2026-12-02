import { expect, test, type Locator } from "@playwright/test"

import { ON_A_PHONE, SAVED, STORED_VERSION } from "../src/media/sheet-words"
import { REFERENCES_BOOK, REFERENCES_FORMULA, REFERENCES_PROMPT, REFERENCES_REPLY } from "./model"
import { latestSheet } from "./timeline"
import { FORMULA_BAR, inFiles, opened, SHEET, status, WORKBOOK } from "./workbook"
import { workbook } from "./xlsx"

/** IronCalc's own parts: the canvas it draws the grid on, the outline around the selected cell, and
 * the formula bar's editor. */
const GRID_CANVAS = ".ic-worksheet-sheet-canvas"
const CELL_OUTLINE = ".ic-worksheet-cell-outline"
const FORMULA_EDITOR = ".ic-formula-bar-editor-wrapper"
/** How far inside a cell the spec reads the grid, clear of its gridlines and its box's dashes. */
const INSET = 4
const PHONE_READS = "a phone opens every workbook read-only"

type Point = { x: number; y: number }
/** Where to read A2 in the range the formula sums, B2 that it leaves out, B1 that it adds, and C1
 * that holds it. */
type Cells = { range: Point; unreferenced: Point; cell: Point; formula: Point }

/** Where to read the cell the viewer selects after `key`. */
async function selected(viewer: Locator, key: string): Promise<Point> {
  await viewer.page().keyboard.press(key)
  const box = (await viewer.locator(CELL_OUTLINE).boundingBox())!
  return { x: box.x + INSET, y: box.y + INSET }
}

/** Selects A2, B2, B1 and then C1 from A1, and answers where to read each. */
async function walked(viewer: Locator): Promise<Cells> {
  await viewer.locator(WORKBOOK).focus()
  const range = await selected(viewer, "ArrowDown")
  const unreferenced = await selected(viewer, "ArrowRight")
  const cell = await selected(viewer, "ArrowUp")
  const formula = await selected(viewer, "ArrowRight")
  await expect(viewer.locator(FORMULA_BAR)).toContainText(REFERENCES_FORMULA)
  return { range, unreferenced, cell, formula }
}

/** The color the grid draws at each of `points`. */
function colors(viewer: Locator, points: Point[]): Promise<string[]> {
  return viewer.locator(GRID_CANVAS).evaluate((canvas: HTMLCanvasElement, points) => {
    const rect = canvas.getBoundingClientRect()
    const scale = canvas.width / rect.width
    const context = canvas.getContext("2d")!
    return points.map(({ x, y }) => context.getImageData(Math.round((x - rect.left) * scale), Math.round((y - rect.top) * scale), 1, 1).data.join())
  }, points)
}

test("a formula cell entered with F2, a double-click or the formula bar boxes each reference in its own color before any typing", async ({ page }, info) => {
  test.skip(info.project.name === "phone", PHONE_READS)
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const values = [1, 2, 3].map((value, row) => ({ at: `A${row + 1}`, value }))
  await opened(page, "references", { [REFERENCES_BOOK]: workbook(SHEET, [...values, { at: "B1", value: 4 }, { at: "C1", formula: REFERENCES_FORMULA }]) })
  const viewer = await inFiles(page, REFERENCES_BOOK)
  await expect(status(viewer)).toHaveText(SAVED)

  const { range, unreferenced, cell, formula } = await walked(viewer)
  const [blank] = await colors(viewer, [unreferenced])
  expect(await colors(viewer, [range, cell, unreferenced]), "a selected formula cell colors nothing").toEqual([blank, blank, blank])

  for (const [how, startEditing] of [
    ["F2", () => page.keyboard.press("F2")],
    ["a double-click", () => page.mouse.dblclick(formula.x, formula.y)],
    ["a click in the formula bar", () => viewer.locator(FORMULA_EDITOR).click()],
  ] as const) {
    await startEditing()
    await expectBoxed(viewer, { range, unreferenced, cell, formula }, blank, how)
    await page.keyboard.press("Escape")
    await expect.poll(() => colors(viewer, [range, cell]), { message: `leaving the edit after ${how} clears the boxes` }).toEqual([blank, blank])
  }
  expect(errors).toEqual([])
})

/** Waits for the grid to box the range and the cell of `cells` in two colors, and leave the
 * unreferenced cell `blank`. */
async function expectBoxed(viewer: Locator, { range, cell, unreferenced }: Cells, blank: string, how: string) {
  await expect
    .poll(async () => {
      const [inRange, atCell, elsewhere] = await colors(viewer, [range, cell, unreferenced])
      return { range: inRange !== blank, cell: atCell !== blank, distinct: inRange !== atCell, elsewhere: elsewhere === blank }
    }, { message: `${how} boxes the range and the cell in two colors, and nothing else` })
    .toEqual({ range: true, cell: true, distinct: true, elsewhere: true })
}

/** Selects C1 in the read-only `viewer` and expects its references boxed, then selects the empty C2
 * and expects them cleared. */
async function expectSelectionBoxed(viewer: Locator, where: string) {
  const cells = await walked(viewer)
  const [blank] = await colors(viewer, [cells.unreferenced])
  await expectBoxed(viewer, cells, blank, `selecting the formula cell in ${where}`)
  await viewer.page().keyboard.press("ArrowDown")
  await expect.poll(() => colors(viewer, [cells.range, cells.cell]), { message: `selecting a cell without a formula in ${where} clears the boxes` }).toEqual([blank, blank])
}

test("a formula cell selected in a stored version, or in a phone's read-only view, boxes each reference in its own color", async ({ page }, info) => {
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  await opened(page, `references-read-${info.project.name}`, {})
  await page.getByTestId("prompt").fill(REFERENCES_PROMPT)
  await page.getByTestId("send").click()
  await expect(page.getByText(REFERENCES_REPLY, { exact: true })).toBeVisible()
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")

  await (await latestSheet(page)).getByRole("button", { name: "Open in Artifacts", exact: true }).click()
  const stored = page.getByTestId("media-panel").getByTestId("sheet-viewer")
  await expect(status(stored)).toHaveText(STORED_VERSION)
  await expectSelectionBoxed(stored, "a stored version")
  if (info.project.name === "phone") {
    const file = await inFiles(page, REFERENCES_BOOK)
    await expect(status(file)).toHaveText(ON_A_PHONE)
    await expectSelectionBoxed(file, "a phone's view of the file")
  }
  expect(errors).toEqual([])
})
