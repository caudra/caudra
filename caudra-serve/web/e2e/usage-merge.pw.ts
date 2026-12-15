import { expect, test } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { merged } from "../client/src/usage/text"
import { signIn, runtime } from "./linked-machine"

const exec = promisify(execFile)
const HOUR = 3600
const MODEL = "example-model"
const ACCOUNT = "team"
const RETIRED = "retired"
const INPUT = 1000
/** Bun, which runs this file only when Playwright's runner is Bun itself. */
const BUN = process.versions.bun === undefined ? "bun" : process.execPath
const USAGE = `/usage?range=${encodeURIComponent('"7d"')}&tab=${encodeURIComponent('"provider_account"')}`

/** Runs `sql` with `params` on the server's `caudra.db` through `bun:sqlite`, answering the rows it returns. */
async function database(stateHome: string, sql: string, ...params: (string | number)[]): Promise<unknown[]> {
  const script = `
    import { Database } from "bun:sqlite"
    const [root, sql, ...params] = JSON.parse(process.argv.at(-1))
    const file = [...new Bun.Glob("**/caudra.db").scanSync({ cwd: root, absolute: true })][0]
    const db = new Database(file, { readwrite: true, create: false })
    db.exec("PRAGMA busy_timeout = 5000")
    console.log(JSON.stringify(db.prepare(sql).all(...params)))
    db.close()
  `
  const { stdout } = await exec(BUN, ["--eval", script, JSON.stringify([stateHome, sql, ...params])])
  return JSON.parse(stdout)
}

test("usage left under an account the node no longer has merges into a current account of its provider", async ({ page }, info) => {
  test.setTimeout(120_000)
  const hub = await runtime()
  const state = hub.env.XDG_STATE_HOME!
  const providersFile = join(hub.env.XDG_CONFIG_HOME!, hub.env.CAUDRA_NAMESPACE!, "providers.toml")
  const providers = await readFile(providersFile, "utf8")
  const name = `E2E usage merge ${info.project.name}`
  const slug = `e2e-usage-merge-${info.project.name}`
  try {
    await writeFile(providersFile, `${providers}\n[${slug}]\ndisplay_name = "${name}"\nprotocol = "openai"\nbase_url = "https://gateway.example.com/v1"\ndiscover_models = false\n[[${slug}.models]]\nid = "${MODEL}"\n[[${slug}.accounts]]\nname = "${ACCOUNT}"\napi_key = "{env:E2E_USAGE_MERGE_KEY}"\n`)
    await signIn(page, hub)
    await page.goto("/nodes/self/providers")
    await expect(page.locator(`[data-testid="provider-pool"][data-provider="${slug}"]`)).toContainText(ACCOUNT)
    const hour = Math.floor(Date.now() / 1000 / HOUR) * HOUR
    for (const account of [ACCOUNT, RETIRED]) {
      await database(state, `INSERT OR REPLACE INTO usage_ledger (bucket_start, provider, provider_account, model, cwd, project, worktree, purpose, ephemeral, subscription, input_tokens, output_tokens, cache_creation, cache_read, cost, priced_turns, unpriced_turns) VALUES (?, ?, ?, ?, ?, ?, ?, 'chat', 0, 0, ${INPUT}, 0, 0, 0, 1, 1, 0)`, hour, slug, account, MODEL, hub.project, hub.project, hub.project)
    }

    await page.goto(USAGE)
    const rows = page.getByRole("main").getByTestId("usage-breakdown-provider_account").getByTestId("usage-breakdown-row")
    await expect(rows.filter({ hasText: `${name} · ${ACCOUNT}` }).getByTestId("usage-merge-row")).toHaveCount(0)
    await rows.filter({ hasText: `${name} · ${RETIRED}` }).getByTestId("usage-merge-row").click()
    const dialog = page.getByTestId("usage-merge-dialog")
    await dialog.getByTestId("usage-merge-target").click()
    await page.getByRole("option", { name: new RegExp(`^${slug}:${ACCOUNT}`) }).click()
    await expect(dialog.getByTestId("usage-merge-target")).toContainText(`${slug}:${ACCOUNT}`)
    await expect(dialog.getByTestId("usage-merge-plan-row").filter({ hasText: "usage_ledger" })).toContainText("1")
    await dialog.getByTestId("usage-merge-submit").click()
    await expect(dialog.getByTestId("usage-merge-result")).toContainText(merged(1))
    await dialog.getByTestId("usage-merge-close").click()

    await expect(rows.filter({ hasText: `${name} · ${RETIRED}` })).toHaveCount(0)
    expect(await database(state, "SELECT provider_account, input_tokens FROM usage_ledger WHERE provider = ?", slug)).toEqual([{ provider_account: ACCOUNT, input_tokens: 2 * INPUT }])
  } finally {
    await writeFile(providersFile, providers)
    await database(state, "DELETE FROM usage_ledger WHERE provider = ?", slug)
  }
})

test("a decision endpoint counted under a provider from the Models tab lists beneath it in usage", async ({ page }, info) => {
  test.setTimeout(120_000)
  const hub = await runtime()
  const state = hub.env.XDG_STATE_HOME!
  const providersFile = join(hub.env.XDG_CONFIG_HOME!, hub.env.CAUDRA_NAMESPACE!, "providers.toml")
  const providers = await readFile(providersFile, "utf8")
  const name = `E2E endpoint owner ${info.project.name}`
  const slug = `e2e-endpoint-owner-${info.project.name}`
  const endpoint = `e2e-judge-${info.project.name}`
  const endpointUsage = `decisions:${endpoint}`
  try {
    await writeFile(providersFile, `${providers}\n[${slug}]\ndisplay_name = "${name}"\nprotocol = "openai"\nbase_url = "https://gateway.example.com/v1"\ndiscover_models = false\n[[${slug}.models]]\nid = "${MODEL}"\n\n[decisions.${endpoint}]\nprotocol = "openai"\nbase_url = "http://127.0.0.1:9/v1"\nmodel = "decision-1"\n`)
    const hour = Math.floor(Date.now() / 1000 / HOUR) * HOUR
    for (const [provider, model] of [[slug, MODEL], [endpointUsage, "decision-1"]]) {
      await database(state, `INSERT OR REPLACE INTO usage_ledger (bucket_start, provider, provider_account, model, cwd, project, worktree, purpose, ephemeral, subscription, input_tokens, output_tokens, cache_creation, cache_read, cost, priced_turns, unpriced_turns) VALUES (?, ?, '', ?, ?, ?, ?, 'decision', 0, 0, ${INPUT}, 0, 0, 0, 1, 1, 0)`, hour, provider, model, hub.project, hub.project, hub.project)
    }
    await signIn(page, hub)

    await page.goto("/nodes/self/models")
    await page.locator(`[data-endpoint="${endpoint}"]`).getByTestId("model-menu").click()
    await page.getByTestId("model-edit").click()
    const dialog = page.getByTestId("model-dialog")
    await dialog.getByTestId("model-usage-provider").click()
    await page.getByRole("option", { name, exact: true }).click()
    await dialog.getByTestId("model-save").click()
    await expect(dialog).toHaveCount(0)

    await page.goto(`/usage?range=${encodeURIComponent('"7d"')}&tab=${encodeURIComponent('"provider"')}`)
    const breakdown = page.getByRole("main").getByTestId("usage-breakdown-provider")
    await expect(breakdown.getByTestId("usage-breakdown-row").filter({ hasText: name })).toContainText("$2.00")
    await expect(breakdown.getByTestId("usage-breakdown-endpoint")).toContainText(`${endpoint} (decision model)`)
  } finally {
    await writeFile(providersFile, providers)
    await database(state, "DELETE FROM usage_ledger WHERE provider IN (?, ?)", slug, endpointUsage)
  }
})
