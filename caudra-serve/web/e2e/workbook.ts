import { expect, type BrowserContext, type Locator, type Page, type TestInfo } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { ON_A_PHONE, SAVED } from "../src/media/sheet-words"
import { startSession } from "./actions"
import { SHEET_BOOK, SHEET_PROMPT, SHEET_REPLY } from "./model"

const exec = promisify(execFile)
export const SHEET = "Q1"
/** IronCalc's own parts: the grid that takes the arrow keys, and the bar naming the selected cell
 * and what it holds. */
export const WORKBOOK = ".ic-workbook-container"
export const FORMULA_BAR = ".ic-formula-bar-root"
/** A person's pace between keys, so the view's own redraws land while a cell is being typed in. */
const KEY_DELAY_MS = 150

/** Signs in, runs the sheet scenario in a new repository named for `name`, and answers the
 * repository, the workbook's file, and the page errors, policy violations and requests to other
 * origins seen from then on. */
export async function editBudget(page: Page, context: BrowserContext, info: TestInfo, name: string) {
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
  return { root, file: join(root, SHEET_BOOK), errors, external }
}

/** What the toolbar of a view of the file on disk says while nothing holds it: a phone only reads. */
export function onDisk(info: TestInfo): string {
  return info.project.name === "phone" ? ON_A_PHONE : SAVED
}

/** The line atop `viewer` that says where its edits are, apart from the list of changes beside the
 * grid, which may give the same words as why it offers no revert. */
export function status(viewer: Locator): Locator {
  return viewer.getByRole("status")
}

/** Loads the open session's page with the workbook in a Files tab, and answers its viewer. */
export async function openInFiles(page: Page): Promise<Locator> {
  await page.goto(`${new URL(page.url()).pathname}?file=${SHEET_BOOK}`)
  return page.getByTestId("center-pane").getByTestId("sheet-viewer")
}

/** Moves the viewer's selection by `keys` and expects the formula bar to show `address` holding `content`. */
export async function expectCell(viewer: Locator, keys: string[], address: string, content: string) {
  await viewer.locator(WORKBOOK).focus()
  for (const key of keys) await viewer.page().keyboard.press(key)
  await expect(viewer.locator(FORMULA_BAR)).toContainText(address)
  await expect(viewer.locator(FORMULA_BAR)).toContainText(content)
}

/** Types `value` into the selected cell and enters it, as a person does. */
export async function enter(viewer: Locator, value: string) {
  await viewer.locator(WORKBOOK).focus()
  await viewer.page().keyboard.type(value, { delay: KEY_DELAY_MS })
  await viewer.page().keyboard.press("Enter")
}

/** Waits until `file` no longer holds `before`, which a save of the view writes. */
export async function expectSaved(file: string, before: Buffer, message: string) {
  await expect.poll(async () => (await readFile(file)).equals(before), { message }).toBe(false)
}
