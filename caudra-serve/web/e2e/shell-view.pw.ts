import { expect, test, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile, rm, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { startSession } from "./actions"
import {
  SHELL_MOVE_DONE,
  SHELL_MOVE_PROMPT,
  SHELL_MOVE_RELEASE,
  SHELL_MOVE_REPLY,
  SHELL_MOVE_STARTED,
  SHELL_STOP_PROMPT,
  SHELL_STOP_REPLY,
  SHELL_VIEW_FIRST,
  SHELL_VIEW_PROMPT,
  SHELL_VIEW_RELEASE,
  SHELL_VIEW_REPLY,
  SHELL_VIEW_SECOND,
} from "./model"
import { closeShellView, shoot } from "./timeline"

const SHOTS = "shell-view"
const NARROW = { width: 820, height: 900 }
const OUTPUT_BOX = "output-box"

interface Runtime {
  binary: string
  project: string
  env: Record<string, string>
}

async function signIn(page: Page): Promise<Runtime> {
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, runtime.project)
  return runtime
}

async function send(page: Page, prompt: string) {
  await page.getByTestId("prompt").fill(prompt)
  await page.getByTestId("send").click()
}

/** Chooses `action` in the view's ⋯ menu. */
async function choose(view: Locator, action: string) {
  await view.getByTestId("shell-view-menu").click()
  await view.page().getByTestId(action).click()
}

test("a background command's view shows what it prints while it runs, then how it ended", async ({ page }, info) => {
  const runtime = await signIn(page)
  const release = join(runtime.project, SHELL_VIEW_RELEASE)
  const view = page.getByTestId("shell-view")
  try {
    await send(page, SHELL_VIEW_PROMPT)
    await expect(page.getByText(SHELL_VIEW_REPLY, { exact: true })).toBeVisible()
    const card = page.getByTestId("background-task").filter({ hasText: SHELL_VIEW_FIRST })
    await card.getByTestId("open-shell").click()

    await expect(view).toHaveAttribute("data-running", "true")
    await expect(view.getByTestId(OUTPUT_BOX)).toContainText(SHELL_VIEW_FIRST)
    await expect(view.getByTestId(OUTPUT_BOX)).toContainText(SHELL_VIEW_SECOND)
    await expect(view.locator('[data-mode="background"]')).toHaveCount(1)
    await shoot(page, info, SHOTS, "01-background-running")
    if (info.project.name === "desktop") {
      await page.setViewportSize(NARROW)
      await shoot(page, info, SHOTS, "02-background-narrow")
      await page.setViewportSize(info.project.use.viewport!)
    }

    await writeFile(release, "")
    await expect(view).toHaveAttribute("data-running", "false")
    await expect(view.getByTestId(OUTPUT_BOX)).toContainText(SHELL_VIEW_SECOND)
    await shoot(page, info, SHOTS, "03-background-settled")
    await closeShellView(view)
  } finally {
    await writeFile(release, "")
    await rm(release, { force: true }).catch(() => undefined)
  }
})

test("a command in the turn moves to the background from its view, which follows it there, and the turn goes on", async ({ page }, info) => {
  const runtime = await signIn(page)
  const release = join(runtime.project, SHELL_MOVE_RELEASE)
  const view = page.getByTestId("shell-view")
  try {
    await send(page, SHELL_MOVE_PROMPT)
    const call = page.locator('[data-testid="tool-card"][data-tool="shell"][data-status="running"]')
    await call.getByTestId("open-shell").click()
    await expect(view).toHaveAttribute("data-task", "")
    await expect(view.getByTestId(OUTPUT_BOX)).toContainText(SHELL_MOVE_STARTED)
    await expect(view.locator('[data-mode="foreground"]')).toHaveCount(1)
    await shoot(page, info, SHOTS, "04-foreground-running")

    await choose(view, "shell-to-background")

    await expect(view).not.toHaveAttribute("data-task", "")
    await expect(page.getByText(SHELL_MOVE_REPLY, { exact: true })).toBeVisible()
    await expect(view).toHaveAttribute("data-running", "true")
    await expect(view.locator('[data-mode="background"]')).toHaveCount(1)
    await expect(view.getByTestId(OUTPUT_BOX)).toContainText(SHELL_MOVE_STARTED)
    await writeFile(release, "")
    await expect(view).toHaveAttribute("data-running", "false")
    await expect(view.getByTestId(OUTPUT_BOX)).toContainText(SHELL_MOVE_DONE)
    await closeShellView(view)
  } finally {
    await writeFile(release, "")
    await rm(release, { force: true }).catch(() => undefined)
  }
})

test("a command in the turn stops from its view once confirmed, and the turn goes on", async ({ page }) => {
  await signIn(page)
  const view = page.getByTestId("shell-view")
  await send(page, SHELL_STOP_PROMPT)
  const call = page.locator('[data-testid="tool-card"][data-tool="shell"][data-status="running"]')
  await call.getByTestId("open-shell").click()
  await expect(view.getByTestId(OUTPUT_BOX)).toContainText(SHELL_MOVE_STARTED)

  await choose(view, "stop-shell")
  await page.getByTestId("confirm-stop-shell").click()

  await expect(page.getByText(SHELL_STOP_REPLY, { exact: true })).toBeVisible()
  await expect(view).toHaveAttribute("data-running", "false")
  await closeShellView(view)
})
