import { test, expect, type Page, type TestInfo } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { promisify } from "node:util"

import { DISPOSABLE_PILL } from "../client/src/computers/templates"

const COMPUTERS_PAGE = "/hub/computers"
const DEVICE_TOKEN = "caudra-device-token"
const COMPUTERS = "/api/n/self/computers"
const RELEASE_BUILD = /[\\/]release[\\/]/
const DISPOSABLE_NAME = /^disposable-/
const SAVED_PATH = "/home/ubuntu/report.txt"
const COMMAND = "make test"
const MIN_TARGET_PX = 44

interface Runtime {
  binary: string
  env: Record<string, string>
  project: string
}

interface Listed {
  name: string
  id: string
  lifecycle?: { boot: number } | null
}

const runtimeOf = async (): Promise<Runtime> => JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))

async function signIn(page: Page, runtime: Runtime) {
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await page.waitForFunction((key) => localStorage.getItem(key) !== null, DEVICE_TOKEN)
}

async function shot(page: Page, state: string, testInfo: TestInfo) {
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS ?? tmpdir(), `${testInfo.project.name}-disposables-${state}.png`), animations: "disabled" })
}

async function installKernel(page: Page) {
  const runtimeCard = page.getByTestId("computers-runtime")
  await expect(runtimeCard.or(page.locator('[data-testid="computer-new"]:enabled'))).toBeVisible()
  if (await runtimeCard.isVisible()) {
    await page.getByTestId("computers-download-kernel").click()
    await expect(runtimeCard).toBeHidden()
  }
}

/** Removes every disposable computer and the computer named `copy`, so a failed run leaves nothing for the next one. */
async function removeLeftovers(page: Page, copy: string) {
  await page.evaluate(async ([key, computers, copy, pattern]) => {
    const headers = { Authorization: `Bearer ${localStorage.getItem(key)}` }
    const listed = (await (await fetch(computers, { headers })).json()) as Listed[]
    const leftover = listed.filter((computer) => computer.name === copy || new RegExp(pattern).test(computer.name))
    for (const computer of leftover) {
      const fence = computer.lifecycle ? `&id=${computer.id}&boot=${computer.lifecycle.boot}` : ""
      await fetch(`${computers}/${computer.name}?stop=true${fence}`, { method: "DELETE", headers })
    }
  }, [DEVICE_TOKEN, COMPUTERS, copy, DISPOSABLE_NAME.source] as const)
}

/** Fails when the page scrolls sideways, as it would on a phone when something overflows. */
async function expectNoOverflow(page: Page) {
  expect(await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)).toBeLessThanOrEqual(0)
}

/** Opens the Start disposable sheet from the Computers page and picks what opens. */
async function openSheet(page: Page, view: "terminal" | "task") {
  await page.getByTestId("disposable-new").click()
  const sheet = page.getByTestId("disposable-sheet")
  await expect(sheet.getByTestId("disposable-source")).toBeVisible()
  await sheet.getByTestId(`template-choice-${view}`).check()
  return sheet
}

/** A person starts a disposable computer from an image, finds it in the list with its time left, reviews the files to
 * save, keeps a copy of it, and runs a command in another one whose output stays after it ends. The server runs the
 * in-memory computers `CAUDRA_COMPUTERS_FAKE` turns on, which only a debug build has. */
test("a person starts a disposable computer, keeps a copy of it, and runs a command in another", async ({ page }, testInfo) => {
  const runtime = await runtimeOf()
  test.skip(RELEASE_BUILD.test(runtime.binary), "a release build runs no in-memory computers")
  const copy = `e2e-kept-${testInfo.project.name}`
  await signIn(page, runtime)
  try {
    await page.goto(COMPUTERS_PAGE)
    await installKernel(page)

    const sheet = await openSheet(page, "terminal")
    await expect(sheet.getByTestId("disposable-network")).toBeVisible()
    await expect(sheet.getByTestId("disposable-summary")).toBeVisible()
    const start = sheet.getByTestId("disposable-start")
    if (testInfo.project.use.hasTouch) expect((await start.boundingBox())!.height).toBeGreaterThanOrEqual(MIN_TARGET_PX)
    await expectNoOverflow(page)
    await shot(page, "sheet", testInfo)
    await start.click()
    await expect(sheet).toBeHidden()

    await page.goto(COMPUTERS_PAGE)
    const row = page.getByTestId("computer-row").filter({ has: page.getByTestId("computer-kind").filter({ hasText: DISPOSABLE_PILL }) }).first()
    await expect(row.getByTestId("computer-left")).toBeVisible()
    await expect(row.getByTestId("computer-open-terminal")).toBeVisible()
    await expectNoOverflow(page)
    await shot(page, "list", testInfo)

    await row.getByTestId("computer-menu").click()
    await page.getByTestId("computer-save-files").click()
    const save = page.getByTestId("save-files-dialog")
    await save.getByTestId("save-files-path").fill(SAVED_PATH)
    await save.getByTestId("save-files-add").click()
    await expect(save.getByTestId("save-files-item")).toHaveCount(1)
    await shot(page, "save-files", testInfo)
    await page.keyboard.press("Escape")
    await expect(save).toBeHidden()
    await expect(row.getByTestId("computer-menu")).toBeFocused()

    await row.getByTestId("computer-menu").click()
    await page.getByTestId("computer-keep").click()
    const keep = page.getByTestId("keep-dialog")
    await keep.getByTestId("copy-name").fill(copy)
    await shot(page, "keep", testInfo)
    await keep.getByTestId("copy-confirm").click()
    await expect(keep).toBeHidden()
    await expect(page.locator(`[data-computer="${copy}"]`)).toBeVisible()
    await expect(row).toBeHidden()

    const task = await openSheet(page, "task")
    await task.getByTestId("disposable-command").fill(COMMAND)
    await task.getByTestId("disposable-start").click()
    const taskRow = page.getByTestId("task-row").first()
    await expect(taskRow.getByTestId("task-state")).toHaveAttribute("data-state", "finished")
    await expect(taskRow.getByTestId("task-output")).toBeVisible()
    await expectNoOverflow(page)
    await shot(page, "task", testInfo)
    await taskRow.getByTestId("task-dismiss").click()
    await expect(page.getByTestId("task-row")).toHaveCount(0)
  } finally {
    await removeLeftovers(page, copy)
  }
})
