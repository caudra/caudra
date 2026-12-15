import { expect, test, type Page } from "@playwright/test"
import type { ChildProcess } from "node:child_process"
import { execFile } from "node:child_process"
import { readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { PINNED } from "../client/src/provider-accounts/pool"
import { P } from "../client/src/providers/text"
import { renamedText, renameLabel } from "../client/src/provider-accounts/rename"
import { linkNode, nodeMachine, runtime, signIn, stop } from "./linked-machine"
import { openServerPage } from "./settings"

const exec = promisify(execFile)
const TEAM = "team"
const HOUR = 3600
/** Bun, which runs this file only when Playwright's runner is Bun itself. */
const BUN = process.versions.bun === undefined ? "bun" : process.execPath
const USAGE = `/usage?range=${encodeURIComponent('"7d"')}&measure=${encodeURIComponent('"tokens"')}&split=${encodeURIComponent('"provider_account"')}`

/** Runs `sql` with `params` on the hub's `caudra.db`, through `bun:sqlite` in a Bun process of its own. */
async function ledger(stateHome: string, sql: string, ...params: string[]) {
  const script = `
    import { Database } from "bun:sqlite"
    const [root, sql, ...params] = JSON.parse(process.argv.at(-1))
    const file = [...new Bun.Glob("**/caudra.db").scanSync({ cwd: root, absolute: true })][0]
    const db = new Database(file, { readwrite: true, create: false })
    db.exec("PRAGMA busy_timeout = 5000")
    db.prepare(sql).run(...params)
    db.close()
  `
  await exec(BUN, ["--eval", script, JSON.stringify([stateHome, sql, ...params])])
}

/** Checks or clears every account of `provider` the hub lends `node`, and saves. */
async function lend(page: Page, node: string, provider: string, on: boolean) {
  await page.goto(`/nodes/${node}/providers`)
  await page.locator(`[data-provider-account^="${provider}/"]`).setChecked(on)
  await page.getByTestId("save-hub-provider-accounts").click()
  await expect(page.getByTestId("node-hub-provider-accounts-saved")).toBeVisible()
}

test("a renamed account keeps its pin, usage and lending under the new name", async ({ page }, info) => {
  test.setTimeout(180_000)
  const hub = await runtime()
  const machine = await nodeMachine(hub, `rename-${info.project.name}`)
  const label = `rename box ${info.project.name}`
  const name = `E2E rename ${info.project.name}`
  const file = join(hub.env.XDG_CONFIG_HOME!, hub.env.CAUDRA_NAMESPACE!, "providers.toml")
  const original = await readFile(file, "utf8")
  let box: ChildProcess | undefined
  let slug: string | undefined
  try {
    await signIn(page, hub)
    await openServerPage(page, "nodes")
    const linked = await linkNode(page, hub, machine, label)
    box = linked.node

    await page.goto("/hub/providers")
    await page.getByTestId("hub-add-provider").click()
    await page.getByTestId("provider-name").fill(name)
    await page.getByTestId("provider-base-url").fill("https://gateway.example.com/v1")
    await page.getByTestId("provider-models").fill("example-model")
    await page.getByTestId("provider-key").fill("e2e-rename-test-key")
    const created = page.waitForResponse((r) => r.url().endsWith("/api/hub-provider-accounts/providers") && r.request().method() === "POST")
    await page.getByTestId("provider-save").click()
    slug = (await (await created).json()).provider as string
    await expect(page.locator(`[data-provider="${slug}"]`).first()).toBeVisible()
    await lend(page, linked.id, slug, true)

    await page.goto("/nodes/self/providers")
    const card = page.locator(`[data-testid="provider-pool"][data-provider="${slug}"]`)
    const rename = card.getByTestId("rename-provider-account")
    await expect(rename).toHaveCount(1)
    const from = (await rename.getAttribute("data-name"))!
    await card.getByTestId("selection-pinned").click()
    await page.getByTestId("provider-accounts-save").click()
    await expect(card.getByTestId("next-up")).toHaveText(`${PINNED}: ${from}`)

    const hour = String(Math.floor(Date.now() / 1000 / HOUR) * HOUR)
    await ledger(hub.env.XDG_STATE_HOME!, "INSERT OR REPLACE INTO usage_ledger (bucket_start, provider, provider_account, model, cwd, project, worktree, purpose, ephemeral, subscription, input_tokens, output_tokens, cache_creation, cache_read, cost, priced_turns, unpriced_turns) VALUES (?, ?, ?, 'example-model', ?, ?, ?, 'chat', 0, 0, 1000, 200, 0, 0, 1, 1, 0)", hour, slug, from, hub.project, hub.project, hub.project)

    await card.getByRole("button", { name: renameLabel(from) }).click()
    const dialog = page.getByTestId("rename-provider-account-dialog")
    await dialog.getByTestId("rename-provider-account-name").fill(TEAM)
    await dialog.getByTestId("rename-provider-account-submit").click()
    await expect(dialog).toHaveCount(0)
    await expect(page.getByTestId("provider-accounts-saved")).toHaveText(renamedText(from, TEAM))
    await expect(card.getByRole("button", { name: renameLabel(TEAM) })).toBeFocused()
    await expect(card.getByTestId("next-up")).toHaveText(`${PINNED}: ${TEAM}`)

    await page.goto(USAGE)
    const legend = page.getByRole("main").getByTestId("usage-time-chart").getByTestId("usage-chart-legend").getByRole("button")
    await expect(legend.filter({ hasText: `${name} · ${TEAM}` })).toHaveCount(1)
    await expect(legend.filter({ hasText: `${name} · ${from}` })).toHaveCount(0)

    await page.goto(`/nodes/${linked.id}/providers`)
    await expect(page.locator(`[data-provider-account="${slug}/${TEAM}"]`)).toBeChecked()

    await lend(page, linked.id, slug, false)
    await page.goto("/hub/providers")
    await page.locator(`[data-provider="${slug}"]`).getByRole("button", { name: P.delete, exact: true }).click()
    const deletion = page.getByRole("dialog")
    await deletion.getByRole("checkbox", { name: P.deleteProviderAccounts }).check()
    await deletion.getByRole("button", { name: P.delete, exact: true }).click()
    await expect(page.locator(`[data-provider="${slug}"]`)).toHaveCount(0)
  } finally {
    await stop(box)
    await writeFile(file, original)
    if (slug) await ledger(hub.env.XDG_STATE_HOME!, "DELETE FROM usage_ledger WHERE provider = ?", slug)
  }
})
