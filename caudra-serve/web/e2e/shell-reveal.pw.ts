import { expect, test, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile, rm, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { startSession } from "./actions"
import { SHELL_REVEAL_BACKGROUND, SHELL_REVEAL_PROMPT, SHELL_REVEAL_RELEASE, SHELL_REVEAL_REPLY } from "./model"
import { stopFromCard } from "./timeline"
import { STOP_TASK } from "../client/src/chat/children/words"
import { shellsLabel } from "../src/status/session-status"

const TASKS_PANEL = "tasks"

test("a shell link opens the newest running command, and on a wide screen the Tasks panel at a background one", async ({ page }, info) => {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const release = join(runtime.project, SHELL_REVEAL_RELEASE)
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, runtime.project)
  const desktop = info.project.name === "desktop"
  const background = page.getByTestId("background-task").filter({ hasText: SHELL_REVEAL_BACKGROUND })
  try {
    await page.getByTestId("prompt").fill(SHELL_REVEAL_PROMPT)
    await page.getByTestId("send").click()
    const foreground = page.locator('[data-testid="tool-card"][data-tool="shell"][data-status="running"]')
    await expect(foreground).toBeVisible()
    await expect(background).toBeVisible()
    if ((await foreground.getAttribute("data-open")) === "true") await foreground.locator(".tool-toggle").click()
    await expect(foreground).toHaveAttribute("data-open", "false")

    await followShellLink(page, desktop, 2)

    await expect(foreground).toHaveAttribute("data-open", "true")
    await expect(foreground).toBeInViewport()
    expect(new URL(page.url()).searchParams.get("panel")).not.toBe(TASKS_PANEL)

    await writeFile(release, "")
    await expect(page.getByText(SHELL_REVEAL_REPLY, { exact: true })).toBeVisible()
    const task = new URL((await background.getByRole("link").getAttribute("href"))!, page.url()).searchParams.get("task")
    await page.getByTestId("message-list").evaluate((list) => list.scrollTo(0, 0))

    await followShellLink(page, desktop, 1)

    await expect(background).toBeInViewport()
    const search = new URL(page.url()).searchParams
    if (desktop) {
      expect([search.get("panel"), search.get("task")]).toEqual([TASKS_PANEL, task])
      await expect(page.getByTestId("orchestration-panel")).toBeVisible()
    } else expect(search.get("panel")).not.toBe(TASKS_PANEL)
  } finally {
    await stopFromCard(background, STOP_TASK).catch(() => undefined)
    await rm(release, { force: true })
  }
})

/** Follows the active session's shell link, from its hover card on a wide
 * screen and its row menu on a phone, once its row counts `count` commands. */
async function followShellLink(page: Page, desktop: boolean, count: number) {
  if (!desktop) await page.getByRole("button", { name: "Toggle Sidebar", exact: true }).click()
  const row = page.locator('[data-testid="session-row"][data-active="true"]')
  await expect(row.getByTestId("shell-count")).toContainText(shellsLabel(count))
  if (desktop) {
    await row.hover()
    const card = page.getByTestId("rail-card")
    await card.getByRole("button", { name: shellsLabel(count) }).click()
    await expect(card).toBeHidden()
    await page.mouse.move(0, 0)
  } else {
    await row.locator("xpath=ancestor::li[1]").getByRole("button", { name: /^Actions for / }).click()
    await page.getByRole("menuitem", { name: shellsLabel(count) }).click()
    await expect(row).toBeHidden()
  }
}
