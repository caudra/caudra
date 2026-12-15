import { expect, test, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

import { ALL_WORKTREES, MAIN_CHECKOUT, NO_ACCOUNT, removeFilter } from "../client/src/usage/text"
import { USAGE_OFFLINE } from "../client/src/usage/fleet"
import { testNodeId } from "../client/src/test/ids"
import { startSession } from "./actions"

const exec = promisify(execFile)
const NODES = "/api/nodes"
const NAS = testNodeId("nas")
const HOUR = 3600
const DAY = 24 * HOUR
const OPUS = "anthropic/opus"
const MAX = "Anthropic · max"
const WORK = "Anthropic · work"
const GPT = "openai/gpt"
const GPT_NO_ACCOUNT = `OpenAI · ${NO_ACCOUNT}`
const FEATURE = "linked-feature"
const FIXTURE_TITLE = "Usage fixture"
/** Bun, which runs this file only when Playwright's runner is Bun itself. */
const BUN = process.versions.bun === undefined ? "bun" : process.execPath
/** The fill an SVG shape falls back to when its colour does not resolve. */
const BLACK = "rgb(0, 0, 0)"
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
    const db = new Database(file, { readwrite: true, create: false })
    db.exec("PRAGMA busy_timeout = 5000")
    const linked = project + "/worktrees/${FEATURE}"
    const ledger = db.prepare("INSERT OR REPLACE INTO usage_ledger (bucket_start, provider, provider_account, model, cwd, project, worktree, purpose, ephemeral, subscription, input_tokens, output_tokens, cache_creation, cache_read, cost, priced_turns, unpriced_turns) VALUES (?, ?, ?, ?, ?, ?, ?, 'chat', 0, ?, 1000, 200, 0, 3000, ?, 2, 0)")
    ledger.run(Number(hour), "anthropic", "work", "opus", project, project, project, 0, 2.5)
    ledger.run(Number(twoDaysAgo), "openai", "", "gpt", linked, project, linked, 0, 1)
    ledger.run(Number(hour), "anthropic", "max", "opus", project, project, project, 1, 4)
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

test("project totals include every checkout until a worktree is chosen", async ({ page }) => {
  const { project } = await signIn(page)
  await page.goto("/nodes/self/usage")
  const main = page.getByRole("main")
  const worktree = main.getByTestId("usage-worktree")
  await expect(worktree).toHaveCount(0)
  await expect(main.getByTestId("usage-kpi-billed-value")).toHaveText("$3.50")
  await main.getByTestId("usage-project").click()
  await page.getByRole("option", { name: project, exact: true }).click()
  await expect(worktree).toHaveText(ALL_WORKTREES)
  await expect(main.getByTestId("usage-data")).toHaveAttribute("aria-busy", "false")
  await expect(main.getByTestId("usage-kpi-billed-value")).toHaveText("$3.50")
  await worktree.click()
  await expect(page.getByRole("option", { name: MAIN_CHECKOUT })).toBeVisible()
  await page.getByRole("option", { name: FEATURE, exact: true }).click()
  await expect(main.getByTestId("usage-kpi-billed-value")).toHaveText("$1.00")
  await expect(main.getByTestId("usage-kpi-covered-value")).toHaveText("$0.00")
})

test("the chart stacks each key's bar in its own colour, a bar filters by its key, and a legend entry hides it", async ({ page }) => {
  await signIn(page)
  // Each bar grows in on its own animation clock, so on a loaded machine stacked segments meet only once both settle.
  await page.emulateMedia({ reducedMotion: "reduce" })
  await page.goto(`/usage?range=${encodeURIComponent('"7d"')}&measure=${encodeURIComponent('"tokens"')}&split=${encodeURIComponent('"provider_account"')}`)
  const chart = page.getByRole("main").getByTestId("usage-time-chart")
  const legend = chart.getByTestId("usage-chart-legend").getByRole("button")
  const bars = chart.locator(".recharts-bar-rectangle path")
  await expect(legend).toHaveText([MAX, WORK, GPT_NO_ACCOUNT])
  await expect(bars).toHaveCount(3)

  const fills = () => bars.evaluateAll((paths) => paths.map((path) => getComputedStyle(path).fill))
  await expect.poll(async () => new Set(await fills()).size).toBe(3)
  expect(await fills()).not.toContain(BLACK)
  const [maxBar, workBar] = await bars.evaluateAll((paths) => paths.map((path) => path.getBoundingClientRect().toJSON() as DOMRect))
  expect(Math.abs(workBar!.x - maxBar!.x)).toBeLessThan(1)
  expect(Math.abs(workBar!.bottom - maxBar!.top)).toBeLessThan(1)

  await bars.nth(1).hover()
  const rows = page.getByTestId("usage-tooltip-row")
  await expect(rows).toHaveCount(2)
  await expect(rows.filter({ hasText: WORK })).toHaveCSS("opacity", "1")
  await expect(rows.filter({ hasText: MAX })).not.toHaveCSS("opacity", "1")
  await bars.nth(0).hover()
  await expect(rows.filter({ hasText: MAX })).toHaveCSS("opacity", "1")
  await expect(rows.filter({ hasText: WORK })).not.toHaveCSS("opacity", "1")

  await bars.nth(0).click()
  await expect(page.getByRole("main").getByRole("button", { name: removeFilter("Provider account", MAX) })).toBeVisible()
  await page.goBack()
  await expect(bars).toHaveCount(3)

  await legend.filter({ hasText: WORK }).click()
  await expect(legend.filter({ hasText: WORK })).toHaveAttribute("aria-pressed", "false")
  await expect(legend).toHaveCount(3)
  await expect(bars).toHaveCount(2)
  await legend.filter({ hasText: GPT_NO_ACCOUNT }).click()
  await expect(bars).toHaveCount(1)
  await chart.getByTestId("usage-chart-show-all").click()
  await expect(bars).toHaveCount(3)
})

test("a deep link with a range and a filter opens on that view", async ({ page }) => {
  await signIn(page)
  await page.goto(`/usage?range=${encodeURIComponent('"7d"')}&model=${encodeURIComponent(JSON.stringify(OPUS))}`)
  const main = page.getByRole("main")

  await expect(main.getByTestId("usage-range").getByRole("radio", { name: "7 days" })).toHaveAttribute("aria-checked", "true")
  await expect(main.getByRole("button", { name: removeFilter("Model", OPUS) })).toBeVisible()
  await expect(main.getByTestId("usage-kpi-billed-value")).toHaveText("$2.50")
})
