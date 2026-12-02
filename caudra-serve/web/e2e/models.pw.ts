import { expect, test, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { createServer, type Server } from "node:http"
import type { AddressInfo } from "node:net"
import { promisify } from "node:util"

import { changedNotice, CLASS_EMPTY, KEY_LABELS, NOW_IN_USE, OFF, TURNED_OFF } from "../client/src/models/form"

const exec = promisify(execFile)
const MODELS_PAGE = "/nodes/self/models"
const DECISION_MODEL = "jev-e2e"
const EMBEDDING_MODEL = "nomic-e2e"
const VECTOR = [0.1, 0.2, 0.3]
const REFUSED_PREFIX = "/refused"
const REFUSED_STATUS = 401
const API_KEY = "sk-e2e-canary-models-4417"

async function signIn(page: Page) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
}

/** A decision and embedding server on loopback: it answers every decision with a probability and every embedding with
 * a short vector, and refuses the key of anything under `/refused`. */
async function fakeModels(): Promise<{ origin: string; server: Server }> {
  const server = createServer((request, response) => {
    request.resume()
    request.on("end", () => {
      response.setHeader("Content-Type", "application/json")
      if (request.url?.startsWith(REFUSED_PREFIX)) {
        response.statusCode = REFUSED_STATUS
        response.end(JSON.stringify({ error: { message: "the key was refused" } }))
      } else if (request.url?.endsWith("/embeddings")) {
        response.end(JSON.stringify({ data: [{ embedding: VECTOR }] }))
      } else {
        response.end(JSON.stringify({ model: DECISION_MODEL, answers: { statement_is_true: { type: "noul", noul: 0.97 } }, usage: { input_tokens: 1, output_tokens: 1 } }))
      }
    })
  })
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve))
  return { origin: `http://127.0.0.1:${(server.address() as AddressInfo).port}`, server }
}

/** Adds a custom endpoint of `kind` from the page's Add dialog, tests it there, and saves it. */
async function addCustom(page: Page, kind: "decisions" | "embeddings", fields: { name: string; baseUrl: string; model: string; key?: string }) {
  await page.getByTestId(`models-add-${kind}`).click()
  const dialog = page.getByTestId("model-dialog")
  await dialog.getByTestId("model-preset-custom").click()
  await dialog.getByTestId("model-name").fill(fields.name)
  await dialog.getByTestId("model-base-url").fill(fields.baseUrl)
  await dialog.getByTestId("model-model").fill(fields.model)
  if (fields.key) await dialog.getByTestId("model-key").fill(fields.key)
  await dialog.getByTestId("model-test").click()
  const tested = dialog.getByTestId("model-test-result")
  await expect(tested).not.toHaveAttribute("data-outcome", "testing")
  const outcome = await tested.getAttribute("data-outcome")
  await dialog.getByTestId("model-save").click()
  await expect(dialog).toHaveCount(0)
  return outcome
}

/** Tests a saved endpoint from its card: the Test button, or on a phone the card's menu. */
async function testSaved(page: Page, card: Locator) {
  const button = card.getByTestId("model-test-saved")
  if (await button.isVisible()) return button.click()
  await card.getByTestId("model-menu").click()
  await page.getByTestId("model-test-menu").click()
  await expect(page.getByRole("menu")).toHaveCount(0)
}

async function chooseActive(page: Page, kind: "decisions" | "embeddings", name: string) {
  await page.getByTestId(`models-active-${kind}`).click()
  await page.getByRole("option", { name, exact: true }).click()
}

async function remove(page: Page, card: Locator) {
  await card.getByTestId("model-menu").click()
  await page.getByTestId("model-remove").click()
  await page.getByTestId("model-remove-confirm").click()
  await expect(card).toHaveCount(0)
}

test("the Models tab adds, tests, picks, and removes a node's decision and embedding models, and the key never comes back", async ({ page }, info) => {
  const { origin, server } = await fakeModels()
  const answers: Promise<string>[] = []
  page.on("response", (response) => {
    const json = response.headers()["content-type"]?.startsWith("application/json") ?? false
    if (json && new URL(response.url()).pathname.startsWith("/api/")) answers.push(response.text().catch(() => ""))
  })
  const suffix = info.project.name
  const judge = `judge-${suffix}`
  const vectors = `vectors-${suffix}`
  const refused = `refused-${suffix}`
  try {
    await signIn(page)
    await page.goto(MODELS_PAGE)
    await expect(page.getByTestId("node-section-models")).toHaveAttribute("aria-current", "page")
    await expect(page.getByTestId("models-empty-decisions")).toHaveText(CLASS_EMPTY.decisions)
    await expect(page.getByTestId("models-empty-embeddings")).toHaveText(CLASS_EMPTY.embeddings)

    expect(await addCustom(page, "decisions", { name: judge, baseUrl: origin, model: DECISION_MODEL })).toBe("passed")
    expect(await addCustom(page, "embeddings", { name: vectors, baseUrl: `${origin}/v1`, model: EMBEDDING_MODEL })).toBe("passed")
    expect(await addCustom(page, "embeddings", { name: refused, baseUrl: `${origin}${REFUSED_PREFIX}/v1`, model: EMBEDDING_MODEL, key: API_KEY })).toBe("failed")

    const good = page.locator(`[data-endpoint="${vectors}"]`)
    const bad = page.locator(`[data-endpoint="${refused}"]`)
    await testSaved(page, good)
    await expect(good.getByTestId("model-test-result")).toHaveText(new RegExp(`^${EMBEDDING_MODEL} answered in \\d+ ms with ${VECTOR.length} dimensions$`))
    await testSaved(page, bad)
    await expect(bad.getByTestId("model-test-result")).toHaveAttribute("data-outcome", "failed")
    await expect(bad.getByTestId("model-key-state")).toContainText(KEY_LABELS.stored)

    await chooseActive(page, "embeddings", OFF)
    await expect(page.getByTestId("models-notice")).toHaveText(TURNED_OFF)
    await chooseActive(page, "embeddings", vectors)
    await expect(page.getByTestId("models-notice")).toHaveText(NOW_IN_USE)
    await expect(good.getByTestId("model-in-use")).toBeVisible()
    await chooseActive(page, "decisions", judge)
    await chooseActive(page, "decisions", OFF)
    await expect(page.getByTestId("models-notice")).toHaveText(changedNotice(TURNED_OFF, "new_session"))
    await expect(page.locator(`[data-endpoint="${judge}"]`).getByTestId("model-in-use")).toHaveCount(0)

    for (const name of [judge, vectors, refused]) await remove(page, page.locator(`[data-endpoint="${name}"]`))
    await expect(page.getByTestId("models-empty-decisions")).toBeVisible()
    await expect(page.getByTestId("models-empty-embeddings")).toBeVisible()

    const bodies = await Promise.all(answers)
    expect(bodies.some((body) => body.includes(API_KEY))).toBe(false)
  } finally {
    server.close()
  }
})
