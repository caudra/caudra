import { expect, test, type Locator, type Page } from "@playwright/test"
import type { ChildProcess } from "node:child_process"
import { readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"

import { MODELS_ASSIGNMENT_SAVED } from "../client/src/headless/use-hub-provider-accounts"
import { FROM_HUB, KEY_LABELS, nodesFollow } from "../client/src/models/form"
import { linkNode, nodeMachine, runtime, signIn, stop } from "./linked-machine"
import { openServerPage } from "./settings"

const NODE_TIMEOUT = 30_000
const RELOAD_EVERY = 2_000
const BASE_URL = "https://embeddings.example.com/v1"
const EMBEDDING_MODEL = "nomic-e2e"
const API_KEY = "sk-e2e-canary-hub-rename-7731"

async function menuAction(page: Page, card: Locator, action: string) {
  await card.getByTestId("model-menu").click()
  await page.getByTestId(action).click()
  await expect(page.getByRole("menu")).toHaveCount(0)
}

/** Reloads the page until `card` shows on it. */
async function shown(page: Page, card: Locator) {
  await expect(async () => {
    await page.reload()
    await expect(card).toBeVisible({ timeout: RELOAD_EVERY })
  }).toPass({ timeout: NODE_TIMEOUT })
}

/** Checks or clears the hub's embedding endpoint `name` for `node`, and saves. */
async function lend(page: Page, node: string, name: string, on: boolean) {
  await page.goto(`/nodes/${node}/models`)
  const card = page.getByTestId("node-hub-models")
  await card.locator(`[data-testid="node-hub-model"][data-endpoint="embeddings/${name}"]`).getByRole("checkbox").setChecked(on)
  await card.getByTestId("save-hub-models").click()
  await expect(card.getByTestId("node-hub-models-saved")).toHaveText(MODELS_ASSIGNMENT_SAVED)
}

test("a hub renames an embedding model it lends, and the node keeps it in use under the new name", async ({ page }, info) => {
  test.setTimeout(180_000)
  const hub = await runtime()
  const machine = await nodeMachine(hub, `model-rename-${info.project.name}`)
  const label = `model rename box ${info.project.name}`
  const file = join(hub.env.XDG_CONFIG_HOME!, hub.env.CAUDRA_NAMESPACE!, "providers.toml")
  const original = await readFile(file, "utf8")
  const from = `lent-vectors-${info.project.name}`
  const to = `${from}-renamed`
  const card = (name: string) => page.locator(`[data-endpoint="${name}"]`)
  let box: ChildProcess | undefined
  try {
    await signIn(page, hub)
    await openServerPage(page, "nodes")
    const linked = await linkNode(page, hub, machine, label)
    box = linked.node

    await page.goto("/nodes/self/models")
    await page.getByTestId("models-add-embeddings").click()
    const added = page.getByTestId("model-dialog")
    await added.getByTestId("model-preset-custom").click()
    await added.getByTestId("model-name").fill(from)
    await added.getByTestId("model-base-url").fill(BASE_URL)
    await added.getByTestId("model-model").fill(EMBEDDING_MODEL)
    await added.getByTestId("model-key").fill(API_KEY)
    await added.getByTestId("model-save").click()
    await expect(added).toHaveCount(0)

    await lend(page, linked.id, from, true)
    await shown(page, card(from))
    await page.getByTestId("models-active-embeddings").click()
    await page.getByRole("option", { name: from, exact: true }).click()
    await expect(card(from).getByTestId("model-in-use")).toBeVisible()

    await page.goto("/nodes/self/models")
    await menuAction(page, card(from), "model-rename")
    const dialog = page.getByTestId("model-rename-dialog")
    await expect(dialog.getByTestId("model-rename-nodes")).toHaveText(nodesFollow(1))
    await dialog.getByTestId("model-rename-name").fill(to)
    await dialog.getByTestId("model-rename-submit").click()
    await expect(dialog).toHaveCount(0)

    await page.goto(`/nodes/${linked.id}/models`)
    await shown(page, card(to))
    await expect(card(from)).toHaveCount(0)
    await expect(card(to).getByTestId("model-from-hub")).toHaveText(FROM_HUB)
    await expect(card(to).getByTestId("model-in-use")).toBeVisible()
    await expect(card(to).getByTestId("model-key-state")).toContainText(KEY_LABELS.hub)

    await lend(page, linked.id, to, false)
    await page.goto("/nodes/self/models")
    await menuAction(page, card(to), "model-remove")
    await page.getByTestId("model-remove-confirm").click()
    await expect(card(to)).toHaveCount(0)
  } finally {
    await stop(box)
    await writeFile(file, original)
  }
})
