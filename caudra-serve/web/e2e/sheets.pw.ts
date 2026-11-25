import { expect, test, type BrowserContext, type Locator, type Page, type TestInfo } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { AGENT_EDITING, ON_A_PHONE, SAVED, STOP, STORED_VERSION } from "../src/media/sheet-words"
import { startSession } from "./actions"
import { SHEET_AGENT_PROMPT, SHEET_AGENT_RENT, SHEET_AGENT_WAIT, SHEET_BOOK, SHEET_PROMPT, SHEET_RAISED_RENT, SHEET_RENT, SHEET_REPLY } from "./model"
import { latestSheet, shoot } from "./timeline"

const exec = promisify(execFile)
const SHOTS = "sheets"
const SHEET = "Q1"
const SHOWN = `${SHEET}!A1:B3`
/** The sheet's tab below the grid, which offers its menu only while the view edits. */
const SHEET_TAB = new RegExp(`^${SHEET}( Open sheet menu)?$`)
/** IronCalc's own parts: the grid that takes the arrow keys, and the bar naming the selected cell
 * and what it holds. */
const WORKBOOK = ".ic-workbook-container"
const FORMULA_BAR = ".ic-formula-bar-root"
const TO_RENT = ["ArrowDown", "ArrowRight"]
const TYPED_RENT = 1500
/** A person's pace between keys, so the view's own redraws land while a cell is being typed in. */
const KEY_DELAY_MS = 150
const PHONE_READS = "a phone shows a workbook read-only"

/** Signs in, runs the sheet scenario in a new repository named for `name`, and answers the
 * workbook's file and the page errors, policy violations and requests to other origins seen from
 * then on. */
async function editBudget(page: Page, context: BrowserContext, info: TestInfo, name: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, `${name}-${info.project.name}-${info.repeatEachIndex}`)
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
  return { file: join(root, SHEET_BOOK), errors, external }
}

/** What the toolbar of a view of the file on disk says while nothing holds it: a phone only reads. */
function onDisk(info: TestInfo): string {
  return info.project.name === "phone" ? ON_A_PHONE : SAVED
}

/** Loads the open session's page with the workbook in a Files tab, and answers its viewer. */
async function openInFiles(page: Page): Promise<Locator> {
  await page.goto(`${new URL(page.url()).pathname}?file=${SHEET_BOOK}`)
  return page.getByTestId("center-pane").getByTestId("sheet-viewer")
}

/** Opens the workbook of the chat card `call` in Artifacts, at the version the card shows, and
 * answers the panel and its viewer. */
async function openInArtifacts(call: Locator) {
  await call.getByRole("button", { name: "Open in Artifacts", exact: true }).click()
  const panel = call.page().getByTestId("media-panel")
  return { panel, viewer: panel.getByTestId("sheet-viewer") }
}

/** Moves the viewer's selection by `keys` and expects the formula bar to show `address` holding `content`. */
async function expectCell(viewer: Locator, keys: string[], address: string, content: string) {
  await viewer.locator(WORKBOOK).focus()
  for (const key of keys) await viewer.page().keyboard.press(key)
  await expect(viewer.locator(FORMULA_BAR)).toContainText(address)
  await expect(viewer.locator(FORMULA_BAR)).toContainText(content)
}

/** Types `value` into the selected cell and enters it, as a person does. */
async function enter(viewer: Locator, value: string) {
  await viewer.locator(WORKBOOK).focus()
  await viewer.page().keyboard.type(value, { delay: KEY_DELAY_MS })
  await viewer.page().keyboard.press("Enter")
}

/** Waits until `file` no longer holds `before`, which a save of the view writes. */
async function expectSaved(file: string, before: Buffer, message: string) {
  await expect.poll(async () => (await readFile(file)).equals(before), { message }).toBe(false)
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
  await expect(viewer.getByText(STORED_VERSION, { exact: true }), "a chat card opens the version it shows").toBeVisible()
  await expect(viewer.getByRole("tab", { name: SHEET_TAB })).toBeVisible()
  await expectCell(viewer, TO_RENT, "B2", String(SHEET_RAISED_RENT))
  await shoot(page, info, SHOTS, "artifacts")
  const version = panel.getByRole("combobox", { name: "Version" })
  await expect(version, "create, write and set each left a version").toHaveValue("2")

  await version.selectOption({ label: "Version 2" })
  await expect(viewer.getByText(STORED_VERSION, { exact: true })).toBeVisible()
  await expectCell(viewer, TO_RENT, "B2", String(SHEET_RENT))
  await panel.getByRole("button", { name: "Show latest", exact: true }).click()
  await expect(version).toHaveValue("2")
  await expect(viewer.getByText(onDisk(info), { exact: true }), "the latest version is the file").toBeVisible()
  await expectCell(viewer, TO_RENT, "B2", String(SHEET_RAISED_RENT))

  await page.reload()
  await expect(panel.getByTestId("sheet-viewer").getByText(onDisk(info), { exact: true }), "a reload reads the file again").toBeVisible()
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

test("a workbook in the project opens in Files, with its bytes a toggle away", async ({ page, context }, info) => {
  const { errors, external } = await editBudget(page, context, info, "sheet-files")

  const viewer = await openInFiles(page)
  const pane = page.getByTestId("center-pane")
  await expect(viewer.getByText(onDisk(info), { exact: true })).toBeVisible()
  await expect(viewer.getByRole("tab", { name: SHEET_TAB })).toBeVisible()
  await expectCell(viewer, TO_RENT, "B2", String(SHEET_RAISED_RENT))
  await expect(pane.getByRole("textbox", { name: `Editor for ${SHEET_BOOK}`, exact: true })).toHaveCount(0)
  await shoot(page, info, SHOTS, "files")

  await pane.getByRole("button", { name: "Hex", exact: true }).click()
  await expect(viewer).toHaveCount(0)
  await pane.getByRole("button", { name: "Preview", exact: true }).click()
  await expect(viewer.getByText(onDisk(info), { exact: true })).toBeVisible()
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

test("an edit in a Files tab saves to the workbook's file, which opens with it", async ({ page, context }, info) => {
  test.skip(info.project.name === "phone", PHONE_READS)
  const { file, errors, external } = await editBudget(page, context, info, "sheet-edits")
  const before = await readFile(file)

  const viewer = await openInFiles(page)
  await expect(viewer.getByText(SAVED, { exact: true })).toBeVisible()
  await expectCell(viewer, TO_RENT, "B2", String(SHEET_RAISED_RENT))
  await enter(viewer, String(TYPED_RENT))
  await expectSaved(file, before, "a second after the edit, the file holds it")
  await expect(viewer.getByText(SAVED, { exact: true })).toBeVisible()

  await openInFiles(page)
  await expect(viewer.getByText(SAVED, { exact: true })).toBeVisible()
  await expectCell(viewer, TO_RENT, "B2", String(TYPED_RENT))
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

test("a turn that writes the open workbook holds the view read-only with a Stop, and the view edits again once the turn ends", async ({ page, context }, info) => {
  test.skip(info.project.name === "phone", PHONE_READS)
  const { file, errors, external } = await editBudget(page, context, info, "sheet-agent")
  const { panel, viewer } = await openInArtifacts(await latestSheet(page))
  await panel.getByRole("button", { name: "Show latest", exact: true }).click()
  await expect(viewer.getByText(SAVED, { exact: true })).toBeVisible()
  await expectCell(viewer, TO_RENT, "B2", String(SHEET_RAISED_RENT))

  await page.getByTestId("prompt").fill(SHEET_AGENT_PROMPT)
  await page.getByTestId("send").click()
  await expect(page.getByText(SHEET_AGENT_WAIT, { exact: true })).toBeVisible()
  await expect(viewer.getByText(AGENT_EDITING, { exact: true })).toBeVisible()
  await expect(viewer.locator(FORMULA_BAR), "the write reloads the view on the cell it had selected").toContainText("B2")
  await expect(viewer.locator(FORMULA_BAR)).toContainText(String(SHEET_AGENT_RENT))
  await shoot(page, info, SHOTS, "agent-editing")

  await viewer.getByRole("button", { name: STOP, exact: true }).click()
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
  await expect(viewer.getByText(SAVED, { exact: true }), "the view takes edits once the turn ends").toBeVisible()
  const before = await readFile(file)
  await enter(viewer, String(TYPED_RENT))
  await expectSaved(file, before, "an edit after the turn reaches the file")
  await expectCell(viewer, ["ArrowUp"], "B2", String(TYPED_RENT))
  expect(errors).toEqual([])
  expect(external).toEqual([])
})
