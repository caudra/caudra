import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

import { startSession } from "./actions"
import { expectTabCount } from "./tabs"

const COMPUTERS_PAGE = "/hub/computers"
const PREDICT_KEY = "caudra-terminal-predict"
const NEVER_PREDICT = "never"
const TYPED = "hello from the computer"
const DEVICE_TOKEN = "caudra-device-token"
/** Where Cargo puts a release build, whose server never runs the in-memory computers this spec needs. */
const RELEASE_BUILD = /[\\/]release[\\/]/

interface Runtime {
  binary: string
  env: Record<string, string>
  project: string
}

const runtimeOf = async (): Promise<Runtime> => JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))

async function signIn(page: Page, runtime: Runtime) {
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, runtime.project)
}

/** Removes computer `name`, stopping it first, so a failed run leaves nothing for the next project. */
async function removeComputer(page: Page, name: string) {
  await page.evaluate(async ([key, path]) => {
    await fetch(path, { method: "DELETE", headers: { Authorization: `Bearer ${localStorage.getItem(key)}` } })
  }, [DEVICE_TOKEN, `/api/n/self/computers/${name}?stop=true`] as const)
}

/** One server serves every project, so the kernel the first project downloads stays installed for the next, and each
 * project names its own computer. The server runs the in-memory computers `CAUDRA_COMPUTERS_FAKE` turns on, which
 * only a debug build has. */
test("a person downloads the kernel, creates a computer, types in its terminal, then stops and removes it", async ({ page }, testInfo) => {
  const runtime = await runtimeOf()
  test.skip(RELEASE_BUILD.test(runtime.binary), "a release build runs no in-memory computers")
  const name = `e2e-box-${testInfo.project.name}`
  const terminalTab = `[data-testid="terminal-tab"][data-computer="${name}"]`
  await page.addInitScript(([key, value]) => localStorage.setItem(key, value), [PREDICT_KEY, NEVER_PREDICT])
  await signIn(page, runtime)
  try {
    await page.goto(COMPUTERS_PAGE)
    await createAndUse(page, name, terminalTab)
  } finally {
    await removeComputer(page, name)
  }
})

async function createAndUse(page: Page, name: string, terminalTab: string) {
  const runtimeCard = page.getByTestId("computers-runtime")
  const create = page.getByTestId("computer-new")
  await expect(runtimeCard.or(page.locator('[data-testid="computer-new"]:enabled'))).toBeVisible()
  if (await runtimeCard.isVisible()) {
    await expect(create).toBeDisabled()
    await page.getByTestId("computers-download-kernel").click()
    await expect(runtimeCard).toBeHidden()
  }
  await expect(create).toBeEnabled()

  await create.click()
  await page.getByTestId("computer-create-name").fill(name)
  await page.getByTestId("computer-create-submit").click()
  await expect(page.getByTestId("computer-create-dialog")).toBeHidden()
  const row = page.locator(`[data-testid="computer-row"][data-computer="${name}"]`)
  await expect(row.getByTestId("computer-state")).toHaveAttribute("data-state", "running")

  await row.getByTestId("computer-open-terminal").click()
  const tab = page.locator(terminalTab).filter({ visible: true })
  await expect(tab).toBeVisible()
  await page.getByTestId("terminal-screen").click()
  await expect(page.locator(".xterm-helper-textarea")).toBeFocused()
  await page.keyboard.type(TYPED)
  await page.keyboard.press("Enter")
  await expect(page.locator(".xterm-rows")).toContainText(TYPED)
  await page.keyboard.type("exit")
  await page.keyboard.press("Enter")
  await expect(tab).toHaveAttribute("data-exited", "true")
  await page.getByTestId("close-terminal").filter({ visible: true }).click()
  await expectTabCount(page, (scope) => scope.locator(terminalTab), 0)

  await page.goto(COMPUTERS_PAGE)
  await row.getByTestId("computer-stop").click()
  await expect(row.getByTestId("computer-start")).toBeVisible()
  await row.getByTestId("computer-remove").click()
  await page.getByTestId("computer-remove-confirm").click()
  await expect(row).toBeHidden()
}
