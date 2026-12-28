import { PROVIDER } from "../client/src/provider-accounts/fixture"
import { expect, test, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { join } from "node:path"
import { promisify } from "node:util"
import { expectSessionList, showProjectList, startSession } from "./actions"
import { runtime, signIn } from "./linked-machine"
import { ASK_REGION, WEB_ASK_NOTE_PROMPT, WEB_ASK_REPLY } from "./model"
import { hideSidebarSheet } from "./settings"

const exec = promisify(execFile)
const FIRST = "attention-api"
const SECOND = "attention-web"
const SUMMARY = "/api/inbox/summary"
const ACCOUNTS = "/api/n/self/manage/provider-accounts"

async function ask(page: Page, root: string) {
  const path = await startSession(page, root)
  await page.getByTestId("prompt").filter({ visible: true }).fill(WEB_ASK_NOTE_PROMPT)
  await page.getByTestId("send").filter({ visible: true }).click()
  await expect(page.getByTestId("attention-seat").getByText(ASK_REGION.question).filter({ visible: true })).toBeVisible()
  return path.split("/").at(-1)!
}

async function answer(page: Page) {
  const seat = page.getByTestId("attention-seat").filter({ visible: true })
  await seat.getByRole("radio").first().check()
  await seat.getByRole("button", { name: "Answer", exact: true }).click()
  await expect(page.getByText(WEB_ASK_REPLY, { exact: true }).filter({ visible: true })).toBeVisible()
}

test("Needs you counts across projects and keeps updating while collapsed", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "uses the persistent sidebar beside chat")
  const hub = await runtime()
  for (const name of [FIRST, SECOND]) {
    const cwd = join(hub.project, name)
    await exec("git", ["init", "-b", "main", cwd], { env: hub.env })
    await exec("git", [
      "-c", "user.name=Attention", "-c", "user.email=test@example.invalid",
      "commit", "--allow-empty", "--no-gpg-sign", "-m", "Root",
    ], { cwd, env: hub.env })
  }
  let held = 2
  const resets = new Date(Date.now() + 60 * 60_000)
  await page.clock.install()
  await page.route((url) => url.pathname === SUMMARY, async (route) => {
    const response = await route.fetch()
    await route.fulfill({ response, json: { ...await response.json(), held } })
  })
  await page.route((url) => url.pathname === ACCOUNTS, (route) => {
    const account = {
      ...PROVIDER.accounts[0]!, observed_at: new Date().toISOString(), reading_age_secs: 0,
      windows: [{ label: "5h", used_percent: 92, resets_at: resets.toISOString() }], left_percent: 8,
    }
    return route.fulfill({ json: { providers: [{ ...PROVIDER, accounts: [account] }] } })
  })
  await signIn(page, hub)
  const first = await ask(page, join(hub.project, FIRST))
  await page.getByTestId("sidebar-buttons").getByRole("button", { name: "New session", exact: true }).click()
  const second = await ask(page, join(hub.project, SECOND))

  const section = page.getByTestId("needs-you")
  const toggle = section.getByTestId("needs-you-toggle")
  const count = section.getByTestId("needs-you-count")
  const showAll = section.getByTestId("needs-you-open")
  const messages = section.getByTestId("needs-you-group-held")
  const quota = section.getByTestId("needs-you-group-quota:anthropic")
  const overview = page.getByTestId("needs-you-overview")
  const rows = section.getByTestId("session-row")
  const row = (id: string) => section.locator(`[data-testid="session-row"][data-session-id="${id}"]`)
  await expect(section).toHaveCount(1)
  await expect(section).toHaveAccessibleName("Needs you")
  await expect(toggle).toHaveAttribute("aria-expanded", "true")
  await expect(count).toHaveText("5")
  for (const id of [first, second]) await expect(row(id)).toBeVisible()
  await expect(messages).toContainText("2")
  await expect(quota, "the section shows three rows at most").toHaveCount(0)
  await showAll.click()
  for (const text of [FIRST, SECOND, "8% left"]) await expect(overview).toContainText(text)
  await page.keyboard.press("Escape")
  await expect(overview).toBeHidden()

  const search = page.getByTestId("session-search")
  await search.fill("absentattentionneedle")
  await search.press("Enter")
  await expect(page.getByTestId("clear-search")).toBeVisible()
  await expect(page.getByTestId("sessions")).toBeHidden()
  await expect(rows).toHaveCount(2)
  await expect(count).toHaveText("5")
  await page.getByTestId("clear-search").click()

  const tree = await showProjectList(page)
  await tree.getByTestId("project").filter({ hasText: SECOND }).click()
  await expectSessionList(page)
  await row(first).click()
  await expect(page).toHaveURL((url) => url.pathname.endsWith(`/sessions/${first}`))
  await toggle.click()
  await expect(row(second)).toHaveCount(0)
  await expect(row(first), "the open session stays in sight").toBeVisible()
  await expect(count).toHaveText("5")
  await answer(page)
  await expect(count).toHaveText("4")
  await expect(rows).toHaveCount(0)
  await expect(toggle).toHaveAttribute("aria-expanded", "false")
  await showAll.click()
  await expect(overview).toBeVisible()
  await expect(overview).toContainText(SECOND)
  await expect(overview).toContainText("8% left")
  await page.keyboard.press("Escape")
  await expect(overview).toBeHidden()
  await expect(toggle).toHaveAttribute("aria-expanded", "false")
  await toggle.click()
  await row(second).click()
  await expect(page).toHaveURL((url) => url.pathname.endsWith(`/sessions/${second}`))
  await answer(page)
  await expect(count).toHaveText("3")
  await expect(rows).toHaveCount(0)
  await expect(showAll, "nothing is out of sight").toHaveCount(0)
  await messages.click()
  await expect(page.getByTestId("inbox-all-reviews")).toBeVisible()
  await page.keyboard.press("Escape")
  await expect(count).toHaveText("3")
  for (held of [1, 0]) {
    for (const hidden of [true, false]) {
      await page.evaluate(value => {
        Object.defineProperty(document, "hidden", { configurable: true, value })
        document.dispatchEvent(new Event("visibilitychange"))
      }, hidden)
    }
    await expect(count).toHaveText(String(held + 1))
  }
  await expect(quota).toContainText("8% left")
  await quota.click()
  await expect(page.locator("[data-quota-focus]")).toContainText("work")
  await expect(page.getByTestId("attention-nodes")).toContainText("8% left")
  await page.clock.fastForward("01:01:00")
  await expect(page.getByTestId("attention-nodes")).toHaveCount(0)
  await page.getByTestId("leave-fleet").click()
  await expect(section).toHaveCount(0)
})

test("the last answer removes Needs you from the sidebar or phone drawer", async ({ page }, info) => {
  const hub = await runtime()
  await signIn(page, hub)
  await ask(page, hub.project)
  const phone = info.project.name === "phone"
  const drawer = page.getByTestId("drawer-toggle").filter({ visible: true })
  if (phone) await drawer.click()
  const section = page.getByTestId("needs-you")
  await expect(section.getByTestId("needs-you-count")).toHaveText("1")
  if (phone) await hideSidebarSheet(page)
  await answer(page)
  if (phone) await drawer.click()
  await expectSessionList(page)
  await expect(section).toHaveCount(0)
})
