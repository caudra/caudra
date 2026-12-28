import { expect, test } from "@playwright/test"

import { expectSessionList, startSession } from "./actions"
import { runtime, signIn } from "./linked-machine"
import { paletteAction } from "./menus"
import { SPARE_MODEL, STALL_CHILD_LABEL, STALL_CHILD_REPLY, STALL_PROMPT, STALL_REPLY } from "./model"
import { hideSidebarSheet, isPhone, sidebar } from "./settings"
import { shoot } from "./timeline"
import { SWITCH_MODEL } from "../client/src/status/wait-words"

const OPEN_NEEDS_YOU = "Open Needs you"
const SHOTS = "provider-stall"
const TEST_MS = 120_000
const STALL_WAIT_MS = 30_000
const STALLED = `${STALL_CHILD_LABEL} · scripted keeps failing · retrying`

test("a subagent its provider leaves waiting shows in Needs you until it moves to another model", async ({ page }, info) => {
  test.setTimeout(TEST_MS)
  const hub = await runtime()
  const section = page.getByTestId("needs-you")
  const overview = page.getByTestId("needs-you-overview")
  await signIn(page, hub)
  await startSession(page, hub.project)
  await page.getByTestId("prompt").fill(STALL_PROMPT)
  await page.getByTestId("send").click()
  await expect(page.getByText(STALL_REPLY, { exact: true }), "the stall frees the parent").toBeVisible({ timeout: STALL_WAIT_MS })

  await sidebar(page)
  await expect(section.getByTestId("needs-you-count")).toHaveText("1")
  await expect(section.getByTestId("needs-you-open"), "nothing is out of sight").toHaveCount(0)
  await hideSidebarSheet(page)
  await paletteAction(page, OPEN_NEEDS_YOU)
  await expect(overview).toContainText(new RegExp(STALLED, "i"))
  await shoot(page, info, SHOTS, "overview")
  await page.keyboard.press("Escape")
  await expect(overview).toBeHidden()
  await sidebar(page)
  await section.getByTestId("session-row").click()

  const view = page.getByTestId("child-view")
  await expect(view).toBeVisible()
  await shoot(page, info, SHOTS, "child")
  await view.getByRole("button", { name: SWITCH_MODEL }).click()
  await page.getByRole("dialog", { name: "Choose a model" }).getByRole("button", { name: new RegExp(`^${SPARE_MODEL}`, "i") }).click()
  await expect(view.getByText(STALL_CHILD_REPLY, { exact: true })).toBeVisible()
  if (isPhone(page)) await page.getByTestId("back-to-main").click()
  await expectSessionList(await sidebar(page))
  await expect(section).toHaveCount(0)
})
