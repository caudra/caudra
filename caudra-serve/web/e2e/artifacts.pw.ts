import { expect, test } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { ARTIFACTS_AUTO_OPEN_KEY } from "../src/media/auto-open-setting"
import { startSession } from "./actions"
import { ARTIFACTS_LIVE_SECONDS, ARTIFACTS_PROMPT, ARTIFACTS_REPLY, ARTIFACTS_TITLE, artifactPage } from "./model"

const exec = promisify(execFile)
const SAVED = "dashboard.html"
const LIVE_MS = ARTIFACTS_LIVE_SECONDS * 1000
const EXPECT_TIMEOUT_MS = 15_000
const TEST_TIMEOUT_MS = 60_000 + LIVE_MS
const LAST_CODE_CARD = '[data-testid="tool-card"][data-tool="code"]:not([data-nested])'

test("a page the agent renders opens in Artifacts beside the chat, versioned and saved to the project", async ({ page }, info) => {
  test.setTimeout(TEST_TIMEOUT_MS)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, `artifacts-${info.project.name}`)
  await mkdir(root)
  await exec("git", ["init", "-b", "artifacts"], { cwd: root, env: runtime.env })
  await page.addInitScript((key) => localStorage.setItem(key, "on"), ARTIFACTS_AUTO_OPEN_KEY)
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, root)
  await page.getByTestId("prompt").fill(ARTIFACTS_PROMPT)
  await page.getByTestId("send").click()
  const panel = page.getByTestId("media-panel")
  const phone = info.project.name === "phone"
  if (!phone) {
    await expect(panel.locator("iframe").contentFrame().locator("#version")).toHaveText("Dashboard version 2", { timeout: LIVE_MS })
    expect(await page.locator(LAST_CODE_CARD).last().getAttribute("data-status"), "the page opens while the snippet that rendered it still runs").toBe("running")
  }
  await expect(page.getByText(ARTIFACTS_REPLY, { exact: true })).toBeVisible({ timeout: LIVE_MS + EXPECT_TIMEOUT_MS })
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")

  if (phone) {
    await expect(panel).toHaveCount(0)
    expect(page.url()).not.toMatch(/panel=preview/)
    return
  }
  await expect.poll(() => Object.fromEntries(new URL(page.url()).searchParams)).toMatchObject({ panel: "preview", artifact: `page:${ARTIFACTS_TITLE}` })
  await expect(panel.locator("iframe").contentFrame().locator("#version")).toHaveText("Dashboard version 2")
  const version = panel.getByRole("combobox", { name: "Version" })
  await expect(version).toHaveValue("1")
  await version.selectOption({ label: "Version 1" })
  await expect(panel.locator("iframe").contentFrame().locator("#version")).toHaveText("Dashboard version 1")
  await panel.getByRole("button", { name: "Show latest", exact: true }).click()
  await expect(panel.locator("iframe").contentFrame().locator("#version")).toHaveText("Dashboard version 2")

  await panel.getByRole("button", { name: "Save to project", exact: true }).click()
  const dialog = page.getByTestId("save-as")
  await expect(dialog.getByRole("textbox", { name: "File name" })).toHaveValue(`${ARTIFACTS_TITLE}.html`)
  await dialog.getByRole("textbox", { name: "File name" }).fill(SAVED)
  await dialog.getByRole("button", { name: "Save", exact: true }).click()
  await expect(dialog).toHaveCount(0)
  expect(await readFile(join(root, SAVED), "utf8"), "the stored page, with the policy render.html gave it").toContain(artifactPage(2))

  await version.selectOption({ label: "Version 1" })
  await panel.getByRole("button", { name: "Save to project", exact: true }).click()
  await dialog.getByRole("textbox", { name: "File name" }).fill(SAVED)
  await dialog.getByRole("button", { name: "Save", exact: true }).click()
  await dialog.getByRole("button", { name: "Replace", exact: true }).click()
  await expect(dialog).toHaveCount(0)
  expect(await readFile(join(root, SAVED), "utf8")).toContain(artifactPage(1))

  await page.getByRole("button", { name: "Close panel", exact: true }).click()
  await page.reload()
  await expect(page.getByText(ARTIFACTS_REPLY, { exact: true })).toBeVisible()
  await expect(page.getByTestId("media-panel"), "a replayed page leaves the panel closed").toHaveCount(0)
})
