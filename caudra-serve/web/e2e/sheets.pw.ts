import { expect, test, type BrowserContext, type Locator, type Page, type TestInfo } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { startSession } from "./actions"
import { SHEET_BOOK, SHEET_PROMPT, SHEET_RAISED_RENT, SHEET_RENT, SHEET_REPLY } from "./model"
import { latestSheet, shoot } from "./timeline"

const exec = promisify(execFile)
const SHOTS = "sheets"
/** `READ_ONLY` in `src/media/sheet-viewer.tsx`, which the spec cannot import beside IronCalc. */
const READ_ONLY = "Read-only"
const SHEET = "Q1"
const SHOWN = `${SHEET}!A1:B3`
/** IronCalc's own parts: the grid that takes the arrow keys, and the bar naming the selected cell
 * and what it holds. */
const WORKBOOK = ".ic-workbook-container"
const FORMULA_BAR = ".ic-formula-bar-root"
const TO_RENT = ["ArrowDown", "ArrowRight"]

/** Signs in, runs the sheet scenario in a new repository named for `name`, and answers its root
 * and the page errors, policy violations and requests to other origins seen from then on. */
async function editBudget(page: Page, context: BrowserContext, info: TestInfo, name: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, `${name}-${info.project.name}`)
  await mkdir(root)
  await exec("git", ["init", "-b", name], { cwd: root, env: runtime.env })
  const errors: string[] = []
  const external: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  page.on("console", (message) => {
    if (/Content Security Policy|violates.*directive/i.test(message.text())) errors.push(message.text())
  })
  context.on("request", (request) => {
    if (new URL(request.url()).origin !== runtime.origin) external.push(request.url())
  })
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, root)
  await page.getByTestId("prompt").fill(SHEET_PROMPT)
  await page.getByTestId("send").click()
  await expect(page.getByText(SHEET_REPLY, { exact: true })).toBeVisible()
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
  return { root, errors, external }
}

/** Moves the viewer's selection by `keys` and expects the formula bar to show `address` holding `content`. */
async function expectCell(viewer: Locator, keys: string[], address: string, content: string) {
  await viewer.locator(WORKBOOK).focus()
  for (const key of keys) await viewer.page().keyboard.press(key)
  await expect(viewer.locator(FORMULA_BAR)).toContainText(address)
  await expect(viewer.locator(FORMULA_BAR)).toContainText(content)
}

test("a workbook the agent edits shows its cells in the chat and each version read-only in Artifacts", async ({ page, context }, info) => {
  const { errors, external } = await editBudget(page, context, info, "sheets")

  const call = await latestSheet(page)
  const grid = call.getByRole("table", { name: SHOWN, exact: true })
  await expect(grid.getByRole("columnheader", { name: "B", exact: true })).toBeVisible()
  await expect(grid.getByRole("cell", { name: "Rent", exact: true })).toBeVisible()
  await expect(grid.getByRole("cell", { name: String(SHEET_RAISED_RENT), exact: true }), "the rent and the total it sums").toHaveCount(2)
  await expect(call.getByText(`${SHEET_BOOK} · ${SHOWN}`, { exact: true })).toBeVisible()
  await shoot(page, info, SHOTS, "card", call)

  await call.getByRole("button", { name: "Open in Artifacts", exact: true }).click()
  const panel = page.getByTestId("media-panel")
  const viewer = panel.getByTestId("sheet-viewer")
  await expect(viewer.getByText(READ_ONLY, { exact: true })).toBeVisible()
  await expect(viewer.getByRole("tab", { name: SHEET, exact: true })).toBeVisible()
  await expectCell(viewer, TO_RENT, "B2", String(SHEET_RAISED_RENT))
  await shoot(page, info, SHOTS, "artifacts")
  const version = panel.getByRole("combobox", { name: "Version" })
  await expect(version, "create, write and set each left a version").toHaveValue("2")

  await version.selectOption({ label: "Version 2" })
  await expect(viewer.getByText(READ_ONLY, { exact: true })).toBeVisible()
  await expectCell(viewer, TO_RENT, "B2", String(SHEET_RENT))
  await panel.getByRole("button", { name: "Show latest", exact: true }).click()
  await expect(version).toHaveValue("2")
  await expectCell(viewer, TO_RENT, "B2", String(SHEET_RAISED_RENT))

  await page.reload()
  await expect(panel.getByTestId("sheet-viewer").getByText(READ_ONLY, { exact: true }), "a reload reads the stored version").toBeVisible()
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

test("a workbook in the project opens read-only in Files, with its bytes a toggle away", async ({ page, context }, info) => {
  const { errors, external } = await editBudget(page, context, info, "sheet-files")
  const session = new URL(page.url()).pathname

  await page.goto(`${session}?file=${SHEET_BOOK}`)
  const pane = page.getByTestId("center-pane")
  const viewer = pane.getByTestId("sheet-viewer")
  await expect(viewer.getByText(READ_ONLY, { exact: true })).toBeVisible()
  await expect(viewer.getByRole("tab", { name: SHEET, exact: true })).toBeVisible()
  await expectCell(viewer, TO_RENT, "B2", String(SHEET_RAISED_RENT))
  await expect(pane.getByRole("textbox", { name: `Editor for ${SHEET_BOOK}`, exact: true })).toHaveCount(0)
  await shoot(page, info, SHOTS, "files")

  await pane.getByRole("button", { name: "Hex", exact: true }).click()
  await expect(viewer).toHaveCount(0)
  await pane.getByRole("button", { name: "Preview", exact: true }).click()
  await expect(viewer.getByText(READ_ONLY, { exact: true })).toBeVisible()
  expect(errors).toEqual([])
  expect(external).toEqual([])
})
