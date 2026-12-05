import { expect, test, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

import { removeFilter } from "../client/src/usage/text"
import { USAGE_OFFLINE } from "../client/src/usage/fleet"
import { startSession } from "./actions"

const exec = promisify(execFile)
const NODES = "/api/nodes"
const NAS = "n".repeat(43)
const HOUR = 3600
const DAY = 24 * HOUR
const OPUS = "anthropic/opus"
const GPT = "openai/gpt"
const FIXTURE_TITLE = "Usage fixture"
/** Bun, which runs this file only when Playwright's runner is Bun itself. */
const BUN = process.versions.bun === undefined ? "bun" : process.execPath
const COVERAGE_SUMMARY = /\d+ of \d+ nodes included/
const path = (page: Page) => new URL(page.url()).pathname
/** One per project, as every project seeds the one server. */
const fixtureTitle = () => `${FIXTURE_TITLE} ${test.info().project.name}`

interface Runtime {
  binary: string
  env: NodeJS.ProcessEnv
  project: string
}

/**
 * Writes ledger rows and a saved session with per-model usage into the server's `caudra.db`, through `bun:sqlite` in
 * a Bun process of its own, as Playwright's runner is not Bun. The session copies the newest saved one under a new id,
 * so its row has every column the server reads, and is the newest itself.
 */
async function seedUsage(runtime: Runtime) {
  const now = Math.floor(Date.now() / 1000)
  const hour = Math.floor(now / HOUR) * HOUR
  const script = `
    import { Database } from "bun:sqlite"
    const [root, project, hour, twoDaysAgo, now, title] = process.argv.slice(-6)
    const file = [...new Bun.Glob("**/caudra.db").scanSync({ cwd: root, absolute: true })][0]
    const db = new Database(file, { create: false })
    db.exec("PRAGMA busy_timeout = 5000")
    const ledger = db.prepare("INSERT OR REPLACE INTO usage_ledger (bucket_start, provider, credential, model, cwd, purpose, ephemeral, subscription, input_tokens, output_tokens, cache_creation, cache_read, cost, priced_turns, unpriced_turns) VALUES (?, ?, ?, ?, ?, 'chat', 0, ?, 1000, 200, 0, 3000, ?, 2, 0)")
    ledger.run(Number(hour), "anthropic", "work", "opus", project, 0, 2.5)
    ledger.run(Number(twoDaysAgo), "openai", "", "gpt", project, 0, 1)
    ledger.run(Number(hour), "anthropic", "max", "opus", project, 1, 4)
    const id = db.query("SELECT randomblob(16) AS id").get().id
    db.prepare("INSERT INTO sessions (id, format_version, title, cwd, model, created_at, updated_at, token_usage, metadata, workspace_binding) SELECT ?, format_version, ?, cwd, model, created_at, ?, token_usage, metadata, workspace_binding FROM sessions ORDER BY updated_at DESC LIMIT 1").run(id, title, Number(now))
    db.prepare("INSERT INTO model_usage (session_id, model, input_tokens, output_tokens, cache_creation, cache_read, cost, subscription_cost) VALUES (?, 'opus', 1000, 200, 0, 3000, 2.5, NULL)").run(id)
    db.close()
  `
  await exec(BUN, ["--eval", script, runtime.env.XDG_STATE_HOME!, runtime.project, String(hour), String(hour - 2 * DAY), String(now), fixtureTitle()])
}

async function signIn(page: Page): Promise<Runtime> {
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  return runtime
}

/** Lists a paired node that is offline beside the server's own nodes. */
async function withOfflineNode(page: Page) {
  await page.route((url) => url.pathname === NODES, async (route) => {
    const listed = await (await route.fetch()).json()
    await route.fulfill({
      json: [...listed, {
        id: NAS, label: "nas", kind: "remote", online: false, managed: true, no_manage: false, instances: [], sessions: { total: 0, offline: 0 }, scopes: [],
        created_at: null, last_seen: null, revoked_at: null,
      }],
    })
  })
}

test.describe.configure({ mode: "serial" })

test("usage adds up the ledger, leaves an offline node out, filters by a row, and Back restores the view", async ({ page }) => {
  const runtime = await signIn(page)
  await startSession(page, runtime.project)
  await seedUsage(runtime)
  await withOfflineNode(page)

  await page.goto("/usage")
  const main = page.getByRole("main")
  await expect(page.getByTestId("fleet-page-usage")).toHaveAttribute("aria-current", "page")
  await expect(main.getByTestId("usage-kpi-billed-value")).toHaveText("$3.50")
  await expect(main.getByTestId("usage-kpi-covered-value")).toHaveText("$4.00")
  const coverage = main.getByTestId("usage-coverage")
  await expect(coverage).toContainText(COVERAGE_SUMMARY)
  await coverage.getByRole("button").first().click()
  await expect(coverage.getByTestId("usage-coverage-node").filter({ hasText: "nas" })).toContainText(USAGE_OFFLINE)

  await main.getByTestId("usage-breakdown-model").getByRole("button", { name: GPT }).click()
  await expect(main.getByRole("button", { name: removeFilter("Model", GPT) })).toBeVisible()
  await expect(main.getByTestId("usage-kpi-billed-value")).toHaveText("$1.00")
  await page.goBack()
  await expect(main.getByTestId("usage-filters")).toHaveCount(0)
  await expect(main.getByTestId("usage-kpi-billed-value")).toHaveText("$3.50")
})

test("the node tab shows the same machine's usage, and a session opens its sheet from the address", async ({ page }) => {
  await signIn(page)
  await page.goto("/nodes/self/usage")
  const main = page.getByRole("main")
  await expect(page.getByTestId("node-section-usage")).toHaveAttribute("aria-current", "page")
  await expect(main.getByTestId("usage-kpi-billed-value")).toHaveText("$3.50")

  await main.getByTestId("usage-session-row").filter({ hasText: fixtureTitle() }).getByRole("button").click()
  const sheet = page.getByTestId("usage-session-sheet")
  await expect(sheet).toContainText(fixtureTitle())
  await expect(sheet).toContainText("opus")
  const address = page.url()
  expect(new URL(address).searchParams.get("session")).not.toBeNull()

  await page.keyboard.press("Escape")
  await expect(sheet).toHaveCount(0)
  await page.goto(address)
  await expect(page.getByTestId("usage-session-sheet")).toContainText(fixtureTitle())
  expect(path(page)).toBe("/nodes/self/usage")
})

test("a deep link with a range and a filter opens on that view", async ({ page }) => {
  await signIn(page)
  await page.goto(`/usage?range=${encodeURIComponent('"7d"')}&model=${encodeURIComponent(JSON.stringify(OPUS))}`)
  const main = page.getByRole("main")

  await expect(main.getByTestId("usage-range").getByRole("radio", { name: "7 days" })).toHaveAttribute("aria-checked", "true")
  await expect(main.getByRole("button", { name: removeFilter("Model", OPUS) })).toBeVisible()
  await expect(main.getByTestId("usage-kpi-billed-value")).toHaveText("$2.50")
})
