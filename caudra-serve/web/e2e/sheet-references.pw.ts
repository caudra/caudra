import { expect, test, type Locator } from "@playwright/test"

import { SAVED } from "../src/media/sheet-words"
import { FORMULA_BAR, inFiles, opened, SHEET, status, WORKBOOK } from "./workbook"
import { workbook } from "./xlsx"

const BOOK = "references.xlsx"
const FORMULA = "SUM(A1:A3)+B1"
/** IronCalc's own parts: the canvas it draws the grid on, the outline around the selected cell, and
 * the formula bar's editor. */
const GRID_CANVAS = ".ic-worksheet-sheet-canvas"
const CELL_OUTLINE = ".ic-worksheet-cell-outline"
const FORMULA_EDITOR = ".ic-formula-bar-editor-wrapper"
/** How far inside a cell the spec reads the grid, clear of its gridlines and its box's dashes. */
const INSET = 4
const PHONE_READS = "a phone opens every workbook read-only"

type Point = { x: number; y: number }

/** Where to read the cell the viewer selects after `key`. */
async function selected(viewer: Locator, key: string): Promise<Point> {
  await viewer.page().keyboard.press(key)
  const box = (await viewer.locator(CELL_OUTLINE).boundingBox())!
  return { x: box.x + INSET, y: box.y + INSET }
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
  await opened(page, "references", { [BOOK]: workbook(SHEET, [...values, { at: "B1", value: 4 }, { at: "C1", formula: FORMULA }]) })
  const viewer = await inFiles(page, BOOK)
  await expect(status(viewer)).toHaveText(SAVED)

  await viewer.locator(WORKBOOK).focus()
  const range = await selected(viewer, "ArrowDown")
  const unreferenced = await selected(viewer, "ArrowRight")
  const cell = await selected(viewer, "ArrowUp")
  const formula = await selected(viewer, "ArrowRight")
  await expect(viewer.locator(FORMULA_BAR)).toContainText(FORMULA)
  const [blank] = await colors(viewer, [unreferenced])
  expect(await colors(viewer, [range, cell, unreferenced]), "a selected formula cell colors nothing").toEqual([blank, blank, blank])

  for (const [how, startEditing] of [
    ["F2", () => page.keyboard.press("F2")],
    ["a double-click", () => page.mouse.dblclick(formula.x, formula.y)],
    ["a click in the formula bar", () => viewer.locator(FORMULA_EDITOR).click()],
  ] as const) {
    await startEditing()
    await expect
      .poll(async () => {
        const [inRange, atCell, elsewhere] = await colors(viewer, [range, cell, unreferenced])
        return { range: inRange !== blank, cell: atCell !== blank, distinct: inRange !== atCell, elsewhere: elsewhere === blank }
      }, { message: `${how} boxes the range and the cell in two colors, and nothing else` })
      .toEqual({ range: true, cell: true, distinct: true, elsewhere: true })
    await page.keyboard.press("Escape")
    await expect.poll(() => colors(viewer, [range, cell]), { message: `leaving the edit after ${how} clears the boxes` }).toEqual([blank, blank])
  }
  expect(errors).toEqual([])
})
