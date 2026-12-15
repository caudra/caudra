import { expect, test } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { warningText } from "../client/src/providers/rename"
import { signIn, runtime } from "./linked-machine"

const exec = promisify(execFile)
const HOUR = 3600
const MODEL = "example-model"
const ACCOUNT = "team"
const SCRIPTED_DEFAULT = 'default_model = "scripted/scripted"'
const FAVORITES = "model.favorites"
const RENAMED = "providers.renamed"
/** Bun, which runs this file only when Playwright's runner is Bun itself. */
const BUN = process.versions.bun === undefined ? "bun" : process.execPath
const USAGE = `/usage?range=${encodeURIComponent('"7d"')}&measure=${encodeURIComponent('"tokens"')}&split=${encodeURIComponent('"provider_account"')}`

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

test("a renamed provider keeps its account, usage, favorite and default model under the new slug", async ({ page }, info) => {
  test.setTimeout(120_000)
  const hub = await runtime()
  const state = hub.env.XDG_STATE_HOME!
  const config = join(hub.env.XDG_CONFIG_HOME!, hub.env.CAUDRA_NAMESPACE!)
  const providersFile = join(config, "providers.toml")
  const configFile = join(config, "caudra.toml")
  const [providers, original] = await Promise.all([readFile(providersFile, "utf8"), readFile(configFile, "utf8")])
  const name = `E2E provider rename ${info.project.name}`
  const slug = `e2e-provider-rename-${info.project.name}`
  const to = `${slug}-renamed`
  try {
    await writeFile(providersFile, `${providers}\n[${slug}]\ndisplay_name = "${name}"\nprotocol = "openai"\nbase_url = "https://gateway.example.com/v1"\ndiscover_models = false\n[[${slug}.models]]\nid = "${MODEL}"\n[[${slug}.accounts]]\nname = "${ACCOUNT}"\napi_key = "{env:E2E_PROVIDER_RENAME_KEY}"\n`)
    await signIn(page, hub)
    await page.goto("/nodes/self/providers")
    const card = (provider: string) => page.locator(`[data-testid="provider-pool"][data-provider="${provider}"]`)
    await expect(card(slug)).toContainText(ACCOUNT)
    const hour = Math.floor(Date.now() / 1000 / HOUR) * HOUR
    await database(state, "INSERT OR REPLACE INTO usage_ledger (bucket_start, provider, provider_account, model, cwd, project, worktree, purpose, ephemeral, subscription, input_tokens, output_tokens, cache_creation, cache_read, cost, priced_turns, unpriced_turns) VALUES (?, ?, ?, ?, ?, ?, ?, 'chat', 0, 0, 1000, 200, 0, 0, 1, 1, 0)", hour, slug, ACCOUNT, MODEL, hub.project, hub.project, hub.project)
    await database(state, "INSERT OR REPLACE INTO state (scope, key, value, updated_at) VALUES ('global', ?, ?, 0)", FAVORITES, JSON.stringify([`${slug}/${MODEL}`]))
    await writeFile(configFile, original.replace(SCRIPTED_DEFAULT, `default_model = "${slug}/${MODEL}"`))

    await card(slug).getByTestId("rename-provider").click()
    const dialog = page.getByTestId("rename-provider-dialog")
    await expect(dialog).toContainText(`${slug}/model`)
    await dialog.getByTestId("rename-provider-slug").fill(to)
    await dialog.getByTestId("rename-provider-submit").click()
    const keyEnv = (provider: string) => `${provider.toUpperCase().replaceAll("-", "_")}_API_KEY`
    await expect(dialog.getByTestId("rename-provider-warnings")).toContainText(warningText({ kind: "env_name", from: keyEnv(slug), to: keyEnv(to), set: false })!)
    await page.keyboard.press("Escape")
    await expect(dialog).toHaveCount(0)

    await expect(card(to)).toContainText(ACCOUNT)
    await expect(card(slug)).toHaveCount(0)
    expect(await readFile(providersFile, "utf8")).toContain(`[[${to}.accounts]]\nname = "${ACCOUNT}"`)
    expect(await readFile(configFile, "utf8")).toContain(`default_model = "${to}/${MODEL}"`)
    const [favorites] = await database(state, "SELECT value FROM state WHERE scope = 'global' AND key = ?", FAVORITES) as { value: string }[]
    expect(JSON.parse(favorites!.value)).toEqual([`${to}/${MODEL}`])
    const [renamed] = await database(state, "SELECT value FROM state WHERE scope = 'global' AND key = ?", RENAMED) as { value: string }[]
    expect(JSON.parse(renamed!.value)).toMatchObject({ [slug]: { to } })

    await page.goto(USAGE)
    const legend = page.getByRole("main").getByTestId("usage-time-chart").getByTestId("usage-chart-legend").getByRole("button")
    await expect(legend.filter({ hasText: `${name} · ${ACCOUNT}` })).toHaveCount(1)
    await expect(legend.filter({ hasText: `${slug}/${ACCOUNT}` })).toHaveCount(0)
    expect(await database(state, "SELECT provider FROM usage_ledger WHERE provider IN (?, ?)", slug, to)).toEqual([{ provider: to }])
  } finally {
    await Promise.all([writeFile(providersFile, providers), writeFile(configFile, original)])
    await database(state, "DELETE FROM usage_ledger WHERE provider IN (?, ?)", slug, to)
    await database(state, "DELETE FROM state WHERE scope = 'global' AND key IN (?, ?)", FAVORITES, RENAMED)
  }
})
