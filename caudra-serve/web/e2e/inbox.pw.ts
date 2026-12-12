import { expect, test, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

import { NO_COMMISSIONS } from "../client/src/inbox/model"
import { hideSidebarSheet, openSettings } from "./settings"

const exec = promisify(execFile)
const DEVICE_TOKEN = "caudra-device-token"
const TOKENS_PATH = "/api/mail/tokens"
const AGENTS_PATH = "/api/agents"
const SEND_PATH = "/mail/send"
const TEXT = "Deploy 2210 is ready for review"
const OK = 200
const CREATED = 201

/** `body` sent to `path` as the browser signed in on `page`, answering the status and reply. */
async function api(page: Page, path: string, body: unknown): Promise<{ status: number; reply: Record<string, unknown> }> {
  return page.evaluate(
    async ({ key, path, body }) => {
      const response = await fetch(path, {
        method: "POST",
        headers: { Authorization: `Bearer ${localStorage.getItem(key)}`, "Content-Type": "application/json" },
        body: JSON.stringify(body),
      })
      return { status: response.status, reply: (await response.json()) as Record<string, unknown> }
    },
    { key: DEVICE_TOKEN, path, body },
  )
}

test("the Inbox lists a webhook message held for a persistent agent, approving it hands it over, and its Commissions filter reads the hub's commissions", async ({ page }, info) => {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const alias = `e2e-inbox-${info.project.name.replace(/[^a-z0-9]/g, "")}-${Date.now()}`
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()

  const agent = await api(page, AGENTS_PATH, {
    alias,
    node: null,
    definition: {
      cwd: runtime.project,
      model: null,
      profile: null,
      mode: "build",
      inbound_policy: "hold",
      permission_ceiling: "ask",
      enabled: true,
      wake: { max_concurrent: 1, per_hour: 60 },
      budget: null,
    },
  })
  expect(agent.status).toBe(CREATED)
  const webhook = await api(page, TOKENS_PATH, {
    label: alias,
    scopes: { aliases: [`@${alias}`], topics: [] },
    policy: "hold",
    rate_per_minute: 60,
    daily_messages: 100,
    daily_bytes: 1024 * 1024,
    signed: false,
  })
  expect(webhook.status).toBe(CREATED)

  await openSettings(page)
  await page.getByTestId("open-inbox").click()
  const sheet = page.getByRole("dialog", { name: "Inbox", exact: true })
  await expect(sheet).toBeVisible()
  const sent = await fetch(`${runtime.origin}${SEND_PATH}`, {
    method: "POST",
    headers: { Authorization: `Bearer ${webhook.reply.secret}`, "Content-Type": "application/json" },
    body: JSON.stringify({ alias: `@${alias}`, text: TEXT, request_id: `${alias}-sent`, timestamp_ms: Date.now() }),
  })
  expect(sent.status).toBe(OK)

  const held = sheet.getByTestId("inbox-item").filter({ hasText: `@peer_${alias}` })
  await expect(held).toHaveAttribute("data-kind", "held", { timeout: 30_000 })
  await expect(held.getByTestId("inbox-sender")).toContainText("Webhook")
  await held.getByTestId("review-held").click()
  const review = page.getByRole("dialog", { name: "Review message", exact: true })
  await expect(review.getByTestId("held-text")).toHaveText(TEXT)
  await review.getByTestId("approve-held").click()
  await expect(review.getByTestId("review-said")).toHaveText("Approved.")
  await page.keyboard.press("Escape")
  await expect(review).not.toBeVisible()
  await expect(held).toHaveCount(0)

  await sheet.getByTestId("inbox-filter-commissions").click()
  await expect(sheet.getByText(NO_COMMISSIONS)).toBeVisible()
  await expect(sheet.getByTestId("inbox-error")).toHaveCount(0)
  await sheet.getByTestId("inbox-filter-everything").click()

  await page.keyboard.press("Escape")
  await expect(sheet).not.toBeVisible()
  await hideSidebarSheet(page)
})
