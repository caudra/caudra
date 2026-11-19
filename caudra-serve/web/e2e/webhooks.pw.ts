import { expect, test, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

import { openSettings } from "./settings"

const exec = promisify(execFile)
const SEND_PATH = "/api/mail/send"
const ALIAS = "@e2e-webhook-watcher"
const OK = 200
const FORBIDDEN = 403

/** Posts one message to `ALIAS` as a webhook holding `secret`, from outside the page. */
async function send(origin: string, secret: string, requestId: string): Promise<number> {
  const response = await fetch(`${origin}${SEND_PATH}`, {
    method: "POST",
    headers: { Authorization: `Bearer ${secret}`, "Content-Type": "application/json" },
    body: JSON.stringify({ alias: ALIAS, text: "Build 1042 failed", request_id: requestId, timestamp_ms: Date.now() }),
  })
  return response.status
}

async function fill(page: Page, label: string, value: string) {
  await page.getByRole("textbox", { name: label, exact: true }).fill(value)
}

test("the Webhooks sheet creates a token whose secret shows once and posts, then edits and revokes it", async ({ page }, info) => {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const label = `ci-${info.project.name}-${Date.now()}`
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  await openSettings(page)
  await page.getByTestId("open-webhooks").click()
  const sheet = page.getByRole("dialog", { name: "Webhooks", exact: true })
  await expect(sheet).toBeVisible()

  await sheet.getByTestId("new-webhook").click()
  const create = page.getByRole("dialog", { name: "New token", exact: true })
  await fill(page, "Label", label)
  await fill(page, "Messaging names", ALIAS)
  await create.getByTestId("save-webhook").click()
  const shown = page.getByRole("dialog", { name: "Token created", exact: true })
  await expect(shown).toBeVisible()
  const secret = (await shown.getByTestId("webhook-secret").textContent())!
  expect(secret.length).toBeGreaterThan(0)
  await expect(shown.getByTestId("webhook-signing-key")).toHaveCount(0)
  await page.keyboard.press("Escape")
  await expect(shown).not.toBeVisible()
  await expect(page.getByText(secret)).toHaveCount(0)

  const card = sheet.getByTestId("webhook-card").filter({ hasText: label })
  const held = (await card.getByTestId("webhook-policy").textContent())!
  expect(await send(runtime.origin, secret, `${label}-sent`)).toBe(OK)

  await card.getByTestId("edit-webhook").click()
  const edit = page.getByRole("dialog", { name: `Edit ${label}`, exact: true })
  await edit.getByRole("combobox", { name: "Policy", exact: true }).selectOption("accept")
  await edit.getByTestId("save-webhook").click()
  await expect(edit).not.toBeVisible()
  await expect(card.getByTestId("webhook-policy")).not.toHaveText(held)

  await card.getByTestId("revoke-webhook").click()
  await page.getByTestId("confirm-revoke-webhook").click()
  await expect(card).toContainText("Revoked")
  await expect(card.getByTestId("edit-webhook")).toHaveCount(0)
  expect(await send(runtime.origin, secret, `${label}-revoked`)).toBe(FORBIDDEN)

  await page.keyboard.press("Escape")
  await expect(sheet).not.toBeVisible()
  if (info.project.name.startsWith("phone")) {
    const sidebar = page.getByRole("dialog", { name: "Sidebar", exact: true })
    if (await sidebar.isVisible()) await page.keyboard.press("Escape")
    await expect(sidebar).not.toBeVisible()
  }
})
