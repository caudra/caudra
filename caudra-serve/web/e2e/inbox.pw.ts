import { expect, test, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

import { INBOX_PATH } from "../client/src/inbox/api"
import { NO_COMMISSIONS } from "../client/src/inbox/model"
import { partInSpace } from "../client/src/spaces/text"
import { signIn } from "./linked-machine"
import { hideSidebarSheet, openSettings } from "./settings"

const exec = promisify(execFile)
const DEVICE_TOKEN = "caudra-device-token"
const TOKENS_PATH = "/api/mail/tokens"
const AGENTS_PATH = "/api/agents"
const SEND_PATH = "/mail/send"
const TEXT = "Deploy 2210 is ready for review"
const OK = 200
const CREATED = 201
const DAY_MS = 86_400_000
const DOLLAR_MICROS = 1_000_000
const BUDGET = "1/day"
const RAISED_USD = "20"
/** Bun, which runs this file only when Playwright's runner is Bun itself. */
const BUN = process.versions.bun === undefined ? "bun" : process.execPath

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

/** Opens the Inbox from the settings menu, and answers its sheet once the hub answered what waits. */
async function openInbox(page: Page) {
  const read = page.waitForResponse((response) => new URL(response.url()).pathname === INBOX_PATH)
  await openSettings(page)
  await page.getByTestId("open-inbox").click()
  await read
  const sheet = page.getByRole("dialog", { name: "Inbox", exact: true })
  await expect(sheet).toBeVisible()
  return sheet
}

/** Charges a dollar to `space` today, as a reply in it would, through `bun:sqlite` on the server's `caudra.db`. */
async function chargeDollar(stateHome: string, space: string) {
  const script = `
    import { Database } from "bun:sqlite"
    const [root, ...params] = JSON.parse(process.argv.at(-1))
    const file = [...new Bun.Glob("**/caudra.db").scanSync({ cwd: root, absolute: true })][0]
    const db = new Database(file, { readwrite: true, create: false })
    db.exec("PRAGMA busy_timeout = 5000")
    db.prepare("INSERT INTO space_spend (space, node, day, micros, tokens) SELECT id, '', ?, ?, 0 FROM spaces WHERE name = ?").run(...params)
    db.close()
  `
  await exec(BUN, ["--eval", script, JSON.stringify([stateHome, Math.floor(Date.now() / DAY_MS), DOLLAR_MICROS, space])])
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

  const sheet = await openInbox(page)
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

test("a spent budget is raised from the Inbox in the editor of its space, and no longer waits there", async ({ page }, info) => {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const [outer, space] = [`Caudra ${info.project.name}`, `Release ${info.project.name}`]
  for (const args of [[outer], [space, "--in", outer, "--budget", BUDGET]]) await exec(runtime.binary, ["space", "new", ...args], { env: runtime.env, cwd: runtime.project })
  await chargeDollar(runtime.env.XDG_STATE_HOME, space)
  await signIn(page, runtime)
  const sheet = await openInbox(page)
  const spent = sheet.getByTestId("inbox-item").filter({ hasText: `${outer}/${space}` })
  await expect(spent).toHaveAttribute("data-kind", "budget")

  await spent.getByTestId("raise-budget").click()
  await expect(sheet).not.toBeVisible()
  const editor = page.getByRole("dialog", { name: partInSpace("budget", space), exact: true })
  await editor.getByTestId("budget-usd").fill(RAISED_USD)
  await editor.getByTestId("space-edit-save").click()
  await expect(editor).not.toBeVisible()
  await page.goBack()

  await openInbox(page)
  await expect(spent).toHaveCount(0)
  await page.keyboard.press("Escape")
  await hideSidebarSheet(page)
})
