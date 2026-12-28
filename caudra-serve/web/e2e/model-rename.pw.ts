import { expect, test, type Locator, type Page } from "@playwright/test"
import { readFile, writeFile } from "node:fs/promises"
import { createServer, type Server } from "node:http"
import type { AddressInfo } from "node:net"
import { join } from "node:path"

import { KEY_LABELS, NAME_TAKEN, RENAMED } from "../client/src/models/form"
import { runtime, signIn } from "./linked-machine"

const MODELS_PAGE = "/nodes/self/models"
const EMBEDDING_MODEL = "nomic-e2e"
const VECTOR = [0.1, 0.2, 0.3]
const API_KEY = "sk-e2e-canary-rename-2291"

/** An embedding server on loopback that answers every request with a short vector and keeps the authorization of each
 *  `POST`, which is how the hub asks for a vector. The port list of any Caudra on this host sends it a `GET /`. */
async function fakeEmbeddings(): Promise<{ origin: string; server: Server; keys: (string | undefined)[] }> {
  const keys: (string | undefined)[] = []
  const server = createServer((request, response) => {
    if (request.method === "POST") keys.push(request.headers.authorization)
    request.resume()
    request.on("end", () => {
      response.setHeader("Content-Type", "application/json")
      response.end(JSON.stringify({ data: [{ embedding: VECTOR }] }))
    })
  })
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve))
  return { origin: `http://127.0.0.1:${(server.address() as AddressInfo).port}`, server, keys }
}

async function addEmbedding(page: Page, name: string, baseUrl: string, key?: string) {
  await page.getByTestId("models-add-embeddings").click()
  const dialog = page.getByTestId("model-dialog")
  await dialog.getByTestId("model-preset-custom").click()
  await dialog.getByTestId("model-name").fill(name)
  await dialog.getByTestId("model-base-url").fill(baseUrl)
  await dialog.getByTestId("model-model").fill(EMBEDDING_MODEL)
  if (key) await dialog.getByTestId("model-key").fill(key)
  await dialog.getByTestId("model-save").click()
  await expect(dialog).toHaveCount(0)
}

async function menuAction(page: Page, card: Locator, action: string) {
  await card.getByTestId("model-menu").click()
  await page.getByTestId(action).click()
  await expect(page.getByRole("menu")).toHaveCount(0)
}

test("a renamed embedding model keeps its key and stays in use, and cannot take another model's name", async ({ page }, info) => {
  const hub = await runtime()
  const providersFile = join(hub.env.XDG_CONFIG_HOME!, hub.env.CAUDRA_NAMESPACE!, "providers.toml")
  const original = await readFile(providersFile, "utf8")
  const { origin, server, keys } = await fakeEmbeddings()
  const suffix = info.project.name
  const from = `vectors-${suffix}`
  const to = `renamed-${suffix}`
  const other = `other-${suffix}`
  const card = (name: string) => page.locator(`[data-endpoint="${name}"]`)
  try {
    await signIn(page, hub)
    await page.goto(MODELS_PAGE)
    await addEmbedding(page, from, `${origin}/v1`, API_KEY)
    await addEmbedding(page, other, `${origin}/v1`)
    await page.getByTestId("models-active-embeddings").click()
    await page.getByRole("option", { name: from, exact: true }).click()
    await expect(card(from).getByTestId("model-in-use")).toBeVisible()

    await menuAction(page, card(from), "model-rename")
    const dialog = page.getByTestId("model-rename-dialog")
    await dialog.getByTestId("model-rename-name").fill(other)
    await expect(dialog.getByTestId("model-rename-problem")).toHaveText(NAME_TAKEN)
    await expect(dialog.getByTestId("model-rename-submit")).toBeDisabled()
    await dialog.getByTestId("model-rename-name").fill(to)
    await dialog.getByTestId("model-rename-submit").click()
    await expect(dialog).toHaveCount(0)

    await expect(page.getByTestId("models-notice")).toHaveText(RENAMED)
    await expect(card(from)).toHaveCount(0)
    await expect(card(to).getByTestId("model-in-use")).toBeVisible()
    await expect(card(to).getByTestId("model-key-state")).toContainText(KEY_LABELS.stored)
    const providers = await readFile(providersFile, "utf8")
    expect(providers).toContain(`[embeddings.${to}]`)
    expect(providers).not.toContain(`[embeddings.${from}]`)

    const sent = keys.length
    await menuAction(page, card(to), "model-test-menu")
    await expect(card(to).getByTestId("model-test-result")).toHaveAttribute("data-outcome", "passed")
    expect(keys.slice(sent)).toEqual([`Bearer ${API_KEY}`])

    for (const name of [to, other]) {
      await menuAction(page, card(name), "model-remove")
      await page.getByTestId("model-remove-confirm").click()
      await expect(card(name)).toHaveCount(0)
    }
  } finally {
    server.close()
    await writeFile(providersFile, original)
  }
})
