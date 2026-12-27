import { expect, test } from "@playwright/test"

import { expectSessionList, startSession } from "./actions"
import { runtime, signIn } from "./linked-machine"
import { SPARE_MODEL, STALL_CHILD_LABEL, STALL_CHILD_REPLY, STALL_PROMPT, STALL_REPLY } from "./model"
import { shoot } from "./timeline"
import { SWITCH_MODEL } from "../client/src/status/wait-words"

const SHOTS = "provider-stall"
const TEST_MS = 120_000
const STALL_WAIT_MS = 30_000
const STALLED = `${STALL_CHILD_LABEL} · scripted keeps failing · retrying`

test("a subagent its provider leaves waiting shows in Needs you until it moves to another model", async ({ page }, info) => {
  test.setTimeout(TEST_MS)
  const hub = await runtime()
  const phone = info.project.name === "phone"
  const drawer = page.getByTestId("drawer-toggle").filter({ visible: true })
  const section = page.getByTestId("needs-you")
  const overview = page.getByTestId("needs-you-overview")
  await signIn(page, hub)
  await startSession(page, hub.project)
  await page.getByTestId("prompt").fill(STALL_PROMPT)
  await page.getByTestId("send").click()
  await expect(page.getByText(STALL_REPLY, { exact: true }), "the stall frees the parent").toBeVisible({ timeout: STALL_WAIT_MS })

  if (phone) await drawer.click()
  await expect(section.getByTestId("needs-you-count")).toHaveText("1")
  await section.getByTestId("needs-you-open").click()
  await expect(overview).toContainText(new RegExp(STALLED, "i"))
  await shoot(page, info, SHOTS, "overview")
  await page.keyboard.press("Escape")
  await expect(overview).toBeHidden()
  if (phone && !(await section.isVisible())) await drawer.click()
  await section.getByTestId("needs-you-group-session:waiting").click()

  const view = page.getByTestId("child-view")
  await expect(view).toBeVisible()
  await shoot(page, info, SHOTS, "child")
  await view.getByRole("button", { name: SWITCH_MODEL }).click()
  await page.getByRole("dialog", { name: "Choose a model" }).getByRole("button", { name: new RegExp(`^${SPARE_MODEL}`, "i") }).click()
  await expect(view.getByText(STALL_CHILD_REPLY, { exact: true })).toBeVisible()
  if (phone) {
    await page.getByTestId("back-to-main").click()
    await drawer.click()
  }
  await expectSessionList(page)
  await expect(section).toHaveCount(0)
})
