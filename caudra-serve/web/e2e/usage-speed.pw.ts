import { execFile } from "node:child_process"
import { promisify } from "node:util"
import { expect, test } from "@playwright/test"

import { runtime, signIn } from "./linked-machine"

const exec = promisify(execFile)
const BUN = process.versions.bun === undefined ? "bun" : process.execPath

test("resetting one endpoint keeps measurements for the other provider and the decision endpoint", async ({ page }) => {
  const hub = await runtime()
  await signIn(page, hub)
  const model = `speed-${test.info().project.name}-${crypto.randomUUID()}`
  const seed = `
    import { Database } from 'bun:sqlite'
    const [root, model] = process.argv.slice(-2)
    const path = [...new Bun.Glob('**/caudra.db').scanSync({cwd: root, absolute: true})][0]
    const db = new Database(path, { readwrite: true, create: false })
    db.exec('PRAGMA busy_timeout = 5000; PRAGMA foreign_keys = ON')
    const endpoint = db.prepare("INSERT INTO speed_endpoints (kind, provider, origin, tier, model, fast, last_used) VALUES (?, ?, '', '', ?, 0, ?)")
    const sample = db.prepare("INSERT INTO speed_samples (endpoint, recorded_at, purpose, effort, outcome, flags, head_us, first_event_us, first_content_us, last_content_us, done_us, content_events, thinking_bytes, input, cache_read, cache_write, output, reasoning, predicted_ttft_us, predicted_total_us) VALUES (?, ?, ?, NULL, 0, ?, 100000, ?, 120000, ?, ?, ?, 0, 120, 0, 0, ?, 0, 150000, ?)")
    db.transaction(() => {
      const now = Date.now()
      for (const provider of ['anthropic', 'openai']) {
        const id = endpoint.run('chat', provider, model, now).lastInsertRowid
        sample.run(id, now, 'chat', 0, 110000, 900000, 950000, 10, 20, 1000000)
      }
      const id = endpoint.run('decision', 'typesafe', model, now).lastInsertRowid
      sample.run(id, now, 'decision', 4, null, 120000, 120000, 1, 3, 150000)
    })()
    db.close()
  `
  await exec(BUN, ["--eval", seed, hub.env.XDG_STATE_HOME!, model])
  await page.goto("/nodes/self/usage?view=speed")
  const target = page.getByRole("button", { name: `anthropic/${model}`, exact: true })
  const other = page.getByRole("button", { name: `openai/${model}`, exact: true })
  const decision = page.getByRole("row").filter({ has: page.getByRole("button", { name: `typesafe/${model}`, exact: true }) })
  await expect(other).toBeVisible()
  await expect(decision).toContainText("Decisions")
  const row = page.getByRole("row").filter({ has: target })
  await expect(row.locator('[data-label="Decode (tok/s)"] [title="80% confidence interval"]')).toBeVisible()
  await expect(row.locator('[data-label="Confidence"]')).toContainText("Measured")
  await expect(decision.locator('[data-label="Decode (tok/s)"]')).toHaveText("—")
  await target.click()
  await expect(page.getByRole("region", { name: "Confidence" })).toContainText("80% interval")
  await page.getByRole("button", { name: "View as tables" }).click()
  await expect(page.getByRole("table", { name: "Predicted vs. actual time" }).getByText("Measured")).toBeVisible()
  await page.getByRole("button", { name: "Reset endpoint" }).click()
  await page.getByRole("alertdialog").getByRole("button", { name: "Reset", exact: true }).click()
  await expect(page.getByRole("dialog")).toHaveCount(0)
  await expect(target).toHaveCount(0)
  await page.reload()
  await expect(other).toBeVisible()
  await expect(decision).toBeVisible()
  await expect(target).toHaveCount(0)
})
