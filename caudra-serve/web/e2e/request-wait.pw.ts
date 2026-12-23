import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

import { startSession } from "./actions"
import { chatAction } from "./menus"
import { OVERLOADED_PROMPT, OVERLOADED_REPLY, SMOKE_PROMPT, SMOKE_REPLY, WAIT_CHILD_LABEL, WAIT_CHILD_PROMPT, WAIT_PROMPT, WAIT_REPLY } from "./model"
import { delegationCard, expectWait, openConversation, releaseModel, shoot } from "./timeline"
import { RETRY_NOW_LABEL } from "../client/src/controls/model"
import { SEND_AGAIN, SWITCH_MODEL } from "../client/src/status/wait-words"

const SHOTS = "request-wait"
const REPLY_WAIT_MS = 15_000
const CHILD_START_WAIT_MS = 30_000
const CHILD_TEST_MS = 120_000
/** Past the time a request without any history to compare with takes to be called slow. */
const SLOW_WAIT_MS = 45_000

async function openSession(page: Page) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, runtime.project)
}

async function send(page: Page, prompt: string) {
  await page.getByTestId("prompt").fill(prompt)
  await page.getByTestId("send").click()
}

test("a request without output says what it waits for until its reply starts, also in a reopened chat", async ({ page }, info) => {
  await openSession(page)
  const strip = page.getByTestId("status-strip")
  await expectWait(strip.getByTestId("request-wait"), () => send(page, WAIT_PROMPT), async (stage) => {
    await shoot(page, info, SHOTS, `chat-${stage}`)
    if (stage !== "accepted") return
    await page.reload()
    await expect(strip.getByTestId("request-wait")).toHaveText(/scripted accepted the request · \d+s$/i)
  })
})

test("a refused request says when it is tried again and answers at once when told to", async ({ page }, info) => {
  await openSession(page)
  await send(page, OVERLOADED_PROMPT)
  const wait = page.getByTestId("status-strip").getByTestId("request-wait")
  await expect(wait).toHaveText(/ · retrying in \d+s$/)
  await shoot(page, info, SHOTS, "retry")
  const retry = page.getByRole("button", { name: RETRY_NOW_LABEL })
  await expect(page.getByRole("button", { name: SWITCH_MODEL })).toBeVisible()
  await retry.click()
  await expect(page.getByText(OVERLOADED_REPLY, { exact: true })).toBeVisible()
  await expect(wait).toHaveCount(0)
})

test("a slow request is sent again when told to, and the first one ends", async ({ page }, info) => {
  test.setTimeout(CHILD_TEST_MS)
  await openSession(page)
  await send(page, WAIT_PROMPT)
  const wait = page.getByTestId("status-strip").getByTestId("request-wait")
  await releaseModel(page)
  await expect(wait).toHaveText(/accepted the request/, { timeout: REPLY_WAIT_MS })
  const again = page.getByRole("button", { name: SEND_AGAIN })
  await expect(again).toBeVisible({ timeout: SLOW_WAIT_MS })
  await shoot(page, info, SHOTS, "actions")
  await again.click()
  await expect(again).toHaveCount(0)
  await expect(wait).toHaveText(/Waiting for scripted · \d+s$/i)
  await releaseModel(page)
  await releaseModel(page)
  await expect(page.getByText(WAIT_REPLY, { exact: true })).toBeVisible()
  await expect(wait).toHaveCount(0)
})

test("a side question says what its request waits for", async ({ page }, info) => {
  await openSession(page)
  await send(page, SMOKE_PROMPT)
  await expect(page.getByText(SMOKE_REPLY, { exact: true })).toBeVisible({ timeout: REPLY_WAIT_MS })
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
  await chatAction(page, "open-btw", info.project.use.isMobile === true)
  const panel = page.getByTestId("btw-panel")
  const side = panel.getByTestId("btw-input")
  await side.fill(WAIT_PROMPT)
  await expectWait(panel.getByTestId("request-wait"), () => side.press("Enter"), (stage) => shoot(page, info, SHOTS, `side-${stage}`))
})

test("a child's request says what it waits for on its card and in its conversation", async ({ page }, info) => {
  test.setTimeout(CHILD_TEST_MS)
  await openSession(page)
  await send(page, WAIT_CHILD_PROMPT)
  const card = delegationCard(page, { label: WAIT_CHILD_LABEL })
  const step = card.getByTestId("delegation-wait")
  await expect(step).toHaveText(/Waiting for scripted · \d+s$/i, { timeout: CHILD_START_WAIT_MS })
  await shoot(page, info, SHOTS, "card")
  const view = await openConversation(card)
  const wait = view.getByTestId("request-wait")
  await expect(wait).toHaveText(/Waiting for scripted · \d+s$/i)
  await shoot(page, info, SHOTS, "child")
  await releaseModel(page)
  await expect(wait).toHaveText(/scripted accepted the request · \d+s$/i)
  await releaseModel(page)
  await expect(wait).toHaveCount(0)
  await expect(step).toHaveCount(0)
})
