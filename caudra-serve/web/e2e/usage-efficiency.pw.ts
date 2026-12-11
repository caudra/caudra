import { execFile } from "node:child_process"
import { promisify } from "node:util"
import { expect, test } from "@playwright/test"

import { runtime, signIn } from "./linked-machine"

const exec = promisify(execFile)
const BUN = process.versions.bun === undefined ? "bun" : process.execPath

test("efficiency groups seeded tasks by model, leaves mixed ones out until asked, and splits subagent tasks", async ({ page }) => {
  const hub = await runtime()
  await signIn(page, hub)
  const model = `efficiency-${test.info().project.name}-${crypto.randomUUID()}`
  const seed = `
    import { Database } from 'bun:sqlite'
    const [root, model] = process.argv.slice(-2)
    const path = [...new Bun.Glob('**/caudra.db').scanSync({cwd: root, absolute: true})][0]
    const db = new Database(path, {create: false})
    db.exec('PRAGMA busy_timeout = 5000; PRAGMA foreign_keys = ON')
    const task = db.prepare("INSERT INTO efficiency_tasks (session_id, kind, started_at, closed_at, close_reason, outcome, outcome_source, confirmed, uncertain, turns, corrections, provider, model, effort, mixed, task_type, size, cwd, steps, tool_calls, tool_errors, input, cache_read, cache_write, output, reasoning, cost, unpriced, subscription, subagent_cost, compaction_cost, duration_ms) VALUES (randomblob(16), ?, ?, ?, 'new_request', ?, 'judge', 1, ?, 2, ?, ?, ?, 'high', ?, 'feature', 3, '/tmp/efficiency-e2e', 5, 7, 0, 1000, 20000, 500, 800, 100, 0.25, 0, 0, 0, 0, 60000)")
    db.transaction(() => {
      const now = Date.now()
      task.run('main', now - 60000, now, 'succeeded', 1, 0, 'anthropic', model, 0)
      task.run('main', now - 60000, now, 'succeeded', 0, 1, 'anthropic', model, 0)
      task.run('main', now - 60000, now, 'abandoned', 0, 0, 'anthropic', model, 0)
      task.run('main', now - 60000, now, 'succeeded', 0, 0, 'anthropic', model, 1)
      task.run('subagent', now - 60000, now, 'succeeded', 0, 0, 'openai', model, 0)
    })()
    db.close()
  `
  await exec(BUN, ["--eval", seed, hub.env.XDG_STATE_HOME!, model])
  await page.goto("/nodes/self/usage?view=efficiency")
  const label = `anthropic/${model} · high`
  const row = page.getByRole("row").filter({ has: page.getByRole("button", { name: label, exact: true }) })
  await expect(row.locator('[data-label="Tasks"]')).toHaveText("3")
  await expect(row.locator('[data-label="Success"]')).toContainText("67%")
  await expect(row.locator('[data-label="First try"]')).toContainText("33%")
  await page.getByText("Include mixed", { exact: true }).click()
  await expect(row.locator('[data-label="Tasks"]')).toHaveText("4")
  await row.getByRole("button", { name: label, exact: true }).click()
  const sheet = page.getByRole("dialog")
  await expect(sheet.getByRole("table", { name: "Per task" })).toContainText("Turns")
  await expect(sheet.getByRole("table", { name: "Recent tasks" }).getByText("Uncertain")).toBeVisible()
  await page.keyboard.press("Escape")
  await page.getByRole("radio", { name: "Subagent tasks" }).click()
  await expect(page.getByRole("button", { name: `openai/${model} · high`, exact: true })).toBeVisible()
  await expect(page.getByRole("button", { name: label, exact: true })).toHaveCount(0)
})
