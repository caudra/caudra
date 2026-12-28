import { expect, test, type Locator, type Page } from "@playwright/test"
import { readFile } from "node:fs/promises"

import { AGENT_EDITING, SAVED, STOP, STORED_VERSION } from "../src/media/sheet-words"
import { SHEET_AGENT_PROMPT, SHEET_AGENT_RENT, SHEET_AGENT_REPLY, SHEET_AGENT_WAIT, SHEET_BOOK, SHEET_RAISED_RENT, SHEET_RENT } from "./model"
import { latestSheet, shoot } from "./timeline"
import { FORMULA_BAR, SHEET, editBudget, enter, expectCell, expectSaved, onDisk, openInFiles, status } from "./workbook"

const SHOTS = "sheets"
const SHOWN = `${SHEET}!A1:B3`
/** The sheet's tab below the grid, which offers its menu only while the view edits. */
const SHEET_TAB = new RegExp(`^${SHEET}( Open sheet menu)?$`)
const TO_RENT = ["ArrowDown", "ArrowRight"]
const TYPED_RENT = 1500
const PHONE_READS = "a phone shows a workbook read-only"

/** Opens the workbook of the chat card `call` in Artifacts, at the version the card shows, and
 * answers the panel and its viewer. */
async function openInArtifacts(call: Locator) {
  await call.getByRole("button", { name: "Open in Artifacts", exact: true }).click()
  const panel = call.page().getByTestId("media-panel")
  return { panel, viewer: panel.getByTestId("sheet-viewer") }
}

test("a workbook the agent edits shows its cells in the chat, its stored versions read-only in Artifacts, and its file at the latest", async ({ page, context }, info) => {
  const { errors, external } = await editBudget(page, context, info, "sheets")

  const call = await latestSheet(page)
  const grid = call.getByRole("table", { name: SHOWN, exact: true })
  await expect(grid.getByRole("columnheader", { name: "B", exact: true })).toBeVisible()
  await expect(grid.getByRole("cell", { name: "Rent", exact: true })).toBeVisible()
  await expect(grid.getByRole("cell", { name: String(SHEET_RAISED_RENT), exact: true }), "the rent and the total it sums").toHaveCount(2)
  await expect(call.getByText(`${SHEET_BOOK} · ${SHOWN}`, { exact: true })).toBeVisible()
  await shoot(page, info, SHOTS, "card", call)

  const { panel, viewer } = await openInArtifacts(call)
  await expect(status(viewer), "a chat card opens the version it shows").toHaveText(STORED_VERSION)
  await expect(viewer.getByRole("tab", { name: SHEET_TAB })).toBeVisible()
  await expectCell(viewer, TO_RENT, "B2", String(SHEET_RAISED_RENT))
  await shoot(page, info, SHOTS, "artifacts")
  const version = panel.getByRole("combobox", { name: "Version" })
  await expect(version, "create, write and set each left a version").toHaveValue("2")

  await version.selectOption({ label: "Version 2" })
  await expect(status(viewer)).toHaveText(STORED_VERSION)
  await expectCell(viewer, TO_RENT, "B2", String(SHEET_RENT))
  await panel.getByRole("button", { name: "Show latest", exact: true }).click()
  await expect(version).toHaveValue("2")
  await expect(status(viewer), "the latest version is the file").toHaveText(onDisk(info))
  await expectCell(viewer, TO_RENT, "B2", String(SHEET_RAISED_RENT))

  await page.reload()
  await expect(status(panel.getByTestId("sheet-viewer")), "a reload reads the file again").toHaveText(onDisk(info))
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

test("a workbook in the project opens in Files, with its bytes a toggle away", async ({ page, context }, info) => {
  const { errors, external } = await editBudget(page, context, info, "sheet-files")

  const viewer = await openInFiles(page)
  const pane = page.getByTestId("center-pane")
  await expect(status(viewer)).toHaveText(onDisk(info))
  await expect(viewer.getByRole("tab", { name: SHEET_TAB })).toBeVisible()
  await expectCell(viewer, TO_RENT, "B2", String(SHEET_RAISED_RENT))
  await expect(pane.getByRole("textbox", { name: `Editor for ${SHEET_BOOK}`, exact: true })).toHaveCount(0)
  await shoot(page, info, SHOTS, "files")

  await pane.getByRole("button", { name: "Hex", exact: true }).click()
  await expect(viewer).toHaveCount(0)
  await pane.getByRole("button", { name: "Preview", exact: true }).click()
  await expect(status(viewer)).toHaveText(onDisk(info))
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

test("an edit in a Files tab saves to the workbook's file, which opens with it", async ({ page, context }, info) => {
  test.skip(info.project.name === "phone", PHONE_READS)
  const { file, errors, external } = await editBudget(page, context, info, "sheet-edits")
  const before = await readFile(file)

  const viewer = await openInFiles(page)
  await expect(status(viewer)).toHaveText(SAVED)
  await expectCell(viewer, TO_RENT, "B2", String(SHEET_RAISED_RENT))
  await enter(viewer, String(TYPED_RENT))
  await expectSaved(file, before, "a second after the edit, the file holds it")
  await expect(status(viewer)).toHaveText(SAVED)

  await openInFiles(page)
  await expect(status(viewer)).toHaveText(SAVED)
  await expectCell(viewer, TO_RENT, "B2", String(TYPED_RENT))
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

test("a workbook edited in Artifacts keeps its edits into fullscreen and back", async ({ page, context }, info) => {
  test.skip(info.project.name === "phone", PHONE_READS)
  const { file, errors, external } = await editBudget(page, context, info, "sheet-fullscreen")
  const { panel, viewer } = await openInArtifacts(await latestSheet(page))
  await panel.getByRole("button", { name: "Show latest", exact: true }).click()
  await expect(status(viewer)).toHaveText(SAVED)
  await expectCell(viewer, TO_RENT, "B2", String(SHEET_RAISED_RENT))
  const before = await readFile(file)
  await enter(viewer, String(TYPED_RENT))
  await panel.getByRole("button", { name: "Fullscreen", exact: true }).click()

  const dialog = page.getByRole("dialog")
  const filled = dialog.getByTestId("sheet-viewer")
  await expect(status(filled)).toHaveText(SAVED)
  await expectSaved(file, before, "an edit made right before fullscreen reaches the file")
  await expectCell(filled, TO_RENT, "B2", String(TYPED_RENT))
  const typed = await readFile(file)
  await enter(filled, String(SHEET_RENT))
  await shoot(page, info, SHOTS, "fullscreen")
  await dialog.getByRole("button", { name: "Close media", exact: true }).click()
  await expectSaved(file, typed, "an edit made right before closing reaches the file")
  await expect(status(viewer)).toHaveText(SAVED)
  await expectCell(viewer, TO_RENT, "B2", String(SHEET_RENT))
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

test("a sheet call that writes the open workbook holds the view read-only with a Stop, and the view edits again once the call ends, while the turn goes on", async ({ page, context }, info) => {
  test.skip(info.project.name === "phone", PHONE_READS)
  const { file, errors, external } = await editBudget(page, context, info, "sheet-agent")
  const { panel, viewer } = await openInArtifacts(await latestSheet(page))
  await panel.getByRole("button", { name: "Show latest", exact: true }).click()
  await expect(status(viewer)).toHaveText(SAVED)
  await expectCell(viewer, TO_RENT, "B2", String(SHEET_RAISED_RENT))

  try {
    await page.getByTestId("prompt").fill(SHEET_AGENT_PROMPT)
    await page.getByTestId("send").click()
    await expect(status(viewer), "the snippet the model writes holds the view").toHaveText(AGENT_EDITING)
    await expect(viewer.getByRole("button", { name: STOP, exact: true })).toBeVisible()
    await shoot(page, info, SHOTS, "agent-editing")

    await releaseModel(page)
    await expect(page.getByText(SHEET_AGENT_WAIT, { exact: true })).toBeVisible()
    await expect(status(viewer), "the view takes edits once the call ends").toHaveText(SAVED)
    await expect(viewer.locator(FORMULA_BAR), "the write reloads the view on the cell it had selected").toContainText("B2")
    await expect(viewer.locator(FORMULA_BAR)).toContainText(String(SHEET_AGENT_RENT))
    await expect(page.getByTestId("chat"), "the turn goes on").toHaveAttribute("data-busy", "true")
    const before = await readFile(file)
    await enter(viewer, String(TYPED_RENT))
    await expectSaved(file, before, "an edit between the turn's calls reaches the file")
    await expectCell(viewer, ["ArrowUp"], "B2", String(TYPED_RENT))
  } finally {
    await releaseModel(page)
  }
  await expect(page.getByText(SHEET_AGENT_REPLY, { exact: true })).toBeVisible()
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

/** Lets every turn the scripted model holds go on. */
async function releaseModel(page: Page) {
  const { modelOrigin } = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  await page.request.post(`${modelOrigin}/release`)
}
