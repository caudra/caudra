import { expect, test, type Page } from "@playwright/test"
import type { ChildProcess } from "node:child_process"
import { readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"

import { nodesFollow, warningText } from "../client/src/providers/rename"
import { P } from "../client/src/providers/text"
import { linkNode, nodeMachine, runtime, signIn, stop } from "./linked-machine"
import { openServerPage } from "./settings"

const NODE_TIMEOUT = 30_000
const RELOAD_EVERY = 2_000

/** The variable a keyed custom provider falls back to for its key, as `custom_api_key_env` names it. */
const keyVariable = (slug: string) => `${slug.toUpperCase().replaceAll("-", "_")}_API_KEY`

/** Reloads the page until `provider` shows among the node's providers. */
async function listedOnNode(page: Page, provider: string) {
  await expect(async () => {
    await page.reload()
    await expect(page.locator(`[data-provider="${provider}"]`).first()).toBeVisible({ timeout: RELOAD_EVERY })
  }).toPass({ timeout: NODE_TIMEOUT })
}

/** Checks or clears every account of `provider` the hub lends `node`, and saves. */
async function lend(page: Page, node: string, provider: string, on: boolean) {
  await page.goto(`/nodes/${node}/providers`)
  await page.locator(`[data-provider-account^="${provider}/"]`).setChecked(on)
  await page.getByTestId("save-hub-provider-accounts").click()
  await expect(page.getByTestId("node-hub-provider-accounts-saved")).toBeVisible()
}

test("a hub renames a custom provider it lends, and the node keeps its account under the new slug", async ({ page }, info) => {
  test.setTimeout(180_000)
  const hub = await runtime()
  const machine = await nodeMachine(hub, `provider-rename-${info.project.name}`)
  const label = `provider rename box ${info.project.name}`
  const file = join(hub.env.XDG_CONFIG_HOME!, hub.env.CAUDRA_NAMESPACE!, "providers.toml")
  const original = await readFile(file, "utf8")
  let box: ChildProcess | undefined
  try {
    await signIn(page, hub)
    await openServerPage(page, "nodes")
    const linked = await linkNode(page, hub, machine, label)
    box = linked.node

    await page.goto("/hub/providers")
    await page.getByTestId("hub-add-provider").click()
    await page.getByTestId("provider-name").fill(`E2E lent rename ${info.project.name}`)
    await page.getByTestId("provider-base-url").fill("https://gateway.example.com/v1")
    await page.getByTestId("provider-models").fill("example-model")
    await page.getByTestId("provider-key").fill("e2e-lent-rename-key")
    const created = page.waitForResponse((r) => r.url().endsWith("/api/hub-provider-accounts/providers") && r.request().method() === "POST")
    await page.getByTestId("provider-save").click()
    const slug = (await (await created).json()).provider as string
    const to = `${slug}-renamed`
    await expect(page.locator(`[data-provider="${slug}"]`).first()).toBeVisible()
    await lend(page, linked.id, slug, true)
    const borrowed = page.locator(`[data-provider-account^="${slug}/"]`)
    const account = (await borrowed.getAttribute("data-provider-account"))!.slice(slug.length + 1)
    await listedOnNode(page, slug)

    await page.goto("/nodes/self/providers")
    await page.locator(`[data-testid="provider-pool"][data-provider="${slug}"]`).getByTestId("rename-provider").click()
    const dialog = page.getByTestId("rename-provider-dialog")
    await expect(dialog.getByTestId("rename-provider-nodes")).toHaveText(nodesFollow(1))
    await dialog.getByTestId("rename-provider-slug").fill(to)
    await dialog.getByTestId("rename-provider-submit").click()
    await expect(dialog.getByTestId("rename-provider-warnings")).toContainText(warningText({ kind: "env_name", from: keyVariable(slug), to: keyVariable(to), set: false })!)
    await dialog.locator('[data-slot="dialog-footer"]').getByRole("button", { name: P.close, exact: true }).click()
    await expect(dialog).toHaveCount(0)

    await page.goto(`/nodes/${linked.id}/providers`)
    await listedOnNode(page, to)
    await expect(page.locator(`[data-provider-account="${to}/${account}"]`)).toBeChecked()
    await expect(page.locator(`[data-provider="${slug}"]`)).toHaveCount(0)

    await lend(page, linked.id, to, false)
    await page.goto("/hub/providers")
    await page.locator(`[data-provider="${to}"]`).getByRole("button", { name: P.delete, exact: true }).click()
    const deletion = page.getByRole("dialog")
    await deletion.getByRole("checkbox", { name: P.deleteProviderAccounts }).check()
    await deletion.getByRole("button", { name: P.delete, exact: true }).click()
    await expect(page.locator(`[data-provider="${to}"]`)).toHaveCount(0)
  } finally {
    await stop(box)
    await writeFile(file, original)
  }
})
