import { expect, test, type Locator, type Page, type Response } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { createServer, type Server } from "node:http"
import type { AddressInfo } from "node:net"
import { promisify } from "node:util"

import { MODELS_ASSIGNMENT_SAVED } from "../client/src/headless/use-hub-provider-accounts"
import { endpointRefusedBecause, hubModelWords, NEVER_LENT, usedBy } from "../client/src/hub-provider-accounts/text"
import { CHOSEN_BUT_OFF, CLASS_EMPTY, DEFAULT_IMAGE, FROM_HUB, IMAGE_SOURCES, imagesNotListed, KEY_LABELS, LAPSED_NOTICES, NOW_IN_USE, OFF, referenceHint, TURNED_OFF } from "../client/src/models/form"
import { testNodeId } from "../client/src/test/ids"

const exec = promisify(execFile)
const MODELS_PAGE = "/nodes/self/models"
const DECISION_MODEL = "jev-e2e"
const EMBEDDING_MODEL = "nomic-e2e"
const VECTOR = [0.1, 0.2, 0.3]
const LISTED_MODEL = "listed-e2e"
const MODEL_LIST = { data: [{ id: LISTED_MODEL, supported_endpoints: ["/v1/embeddings"], embedding_dimensions: VECTOR.length }] }
const REFUSED_PREFIX = "/refused"
const REFUSED_STATUS = 401
const API_KEY = "sk-e2e-canary-models-4417"
const UNSET_REFERENCE = "{env:CAUDRA_E2E_MODELS_UNSET_KEY}"
const NODES = "/api/nodes"
const GPU = testNodeId("gpu")
const GPU_MODELS = `/api/n/${GPU}/manage/models`
const GPU_LOCAL = `${GPU_MODELS}/embeddings/local`
const GPU_IMAGES = `/api/n/${GPU}/manage/image-models`
const LIST_REASON = "the server answered HTTP 401 when asked for its models"
const GPU_HUB_MODELS = `/api/nodes/${GPU}/hub-models`
const LENT = "hub-judge"
const LEASE_ENDED = "The hub lends this endpoint, but its key lease ended. It is used again once the hub lends the key"
const KEY_UNSET_REASON = "Its key comes from a variable that is not set where the hub runs. Set it there, or save the key on the hub's Models page, to lend it"

async function signIn(page: Page) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
}

/** A decision and embedding server on loopback: it answers every decision with a probability and every embedding with
 * a short vector, lists one embedding model, and refuses the key of anything under `/refused`. */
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
      } else if (request.url?.endsWith("/models")) {
        response.end(JSON.stringify(MODEL_LIST))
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
  const body = async (response: Response | null) => response?.headers()["content-type"]?.startsWith("application/json") ? response.text() : ""
  page.on("requestfinished", (request) => {
    if (new URL(request.url()).pathname.startsWith("/api/")) answers.push(request.response().then(body).catch(() => ""))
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
    const dialog = page.getByTestId("model-dialog")
    await good.getByTestId("model-menu").click()
    await page.getByTestId("model-edit").click()
    await dialog.getByTestId("model-model").click()
    await dialog.getByRole("option", { name: LISTED_MODEL }).click()
    await expect(dialog.getByTestId("model-model")).toHaveValue(LISTED_MODEL)
    await page.keyboard.press("Escape")
    await expect(dialog).toHaveCount(0)
    const edit = async () => {
      await bad.getByTestId("model-menu").click()
      await page.getByTestId("model-edit").click()
    }
    await edit()
    await dialog.getByTestId("model-key").fill(UNSET_REFERENCE)
    await expect(dialog.getByTestId("model-key")).toHaveAttribute("type", "text")
    await dialog.getByTestId("model-save").click()
    await expect(dialog).toHaveCount(0)
    await expect(bad.getByTestId("model-key-state")).toContainText(KEY_LABELS.none)
    await edit()
    await expect(dialog).toContainText(referenceHint(UNSET_REFERENCE))
    await dialog.getByTestId("model-keyless-check").click()
    await dialog.getByTestId("model-save").click()
    await expect(dialog).toHaveCount(0)
    await edit()
    await expect(dialog.getByTestId("model-keyless-check")).toHaveAttribute("aria-checked", "true")
    await page.keyboard.press("Escape")
    await expect(dialog).toHaveCount(0)

    await chooseActive(page, "embeddings", OFF)
    await expect(page.getByTestId("models-notice")).toHaveText(TURNED_OFF)
    await chooseActive(page, "embeddings", vectors)
    await expect(page.getByTestId("models-notice")).toHaveText(NOW_IN_USE)
    await expect(good.getByTestId("model-in-use")).toBeVisible()
    await chooseActive(page, "decisions", judge)
    await chooseActive(page, "decisions", OFF)
    await expect(page.getByTestId("models-notice")).toHaveText(TURNED_OFF)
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

test("This hub's row of Manage nodes switches the hub's own decisions to a model and turns them off", async ({ page }, info) => {
  const { origin, server } = await fakeModels()
  const first = `first-${info.project.name}`
  const second = `second-${info.project.name}`
  const card = (name: string) => page.locator(`[data-testid="hub-model"][data-endpoint="decisions/${name}"]`)
  const dialog = page.getByTestId("manage-nodes-dialog")
  const hubRow = dialog.getByTestId("manage-nodes-hub").getByRole("checkbox")
  const manage = async (name: string, on: boolean, review: string, outcome: "on" | "off") => {
    await card(name).getByTestId("manage-nodes").click()
    await expect(hubRow).toBeChecked({ checked: !on })
    await hubRow.setChecked(on)
    await dialog.getByTestId("manage-nodes-review").click()
    await expect(dialog.getByTestId("manage-nodes-hub-change")).toHaveText(review)
    await dialog.getByTestId("manage-nodes-save").click()
    await expect(dialog.getByTestId("manage-nodes-hub-result")).toHaveAttribute("data-outcome", outcome)
    await dialog.getByTestId("manage-nodes-done").click()
  }
  try {
    await signIn(page)
    await page.goto(MODELS_PAGE)
    for (const name of [first, second]) await addCustom(page, "decisions", { name, baseUrl: origin, model: DECISION_MODEL })
    await chooseActive(page, "decisions", first)
    await expect(page.getByTestId("models-notice")).toContainText(NOW_IN_USE)

    await page.goto("/hub/providers")
    await expect(card(first).getByTestId("hub-model-used-here")).toHaveText(usedBy(true, []))
    await manage(second, true, hubModelWords("decisions", first).review.on, "on")
    await expect(card(second).getByTestId("hub-model-used-here")).toHaveText(usedBy(true, []))
    await expect(card(first).getByTestId("hub-model-used-here")).toHaveCount(0)
    await manage(second, false, hubModelWords("decisions", second).review.off, "off")
    await expect(page.getByTestId("hub-model-used-here")).toHaveCount(0)

    await page.goto(MODELS_PAGE)
    await expect(page.getByTestId("model-in-use")).toHaveCount(0)
    for (const name of [first, second]) await remove(page, page.locator(`[data-endpoint="${name}"]`))
  } finally {
    server.close()
  }
})

/** What a node lists of its models while the hub lends it `hub-judge`, in use, and whether its key lease `ended`. */
function lentListing(ended: boolean) {
  const empty = { protocols: ["openai"], presets: [], applies: "now" }
  const judge = {
    name: LENT, protocol: "openai", base_url: "https://judge.example.com/v1", model: "gpt-judge", dimensions: null, key: ended ? "lease_ended" : "hub", allow_http: false, preset: null, source: "hub", problem: ended ? LEASE_ENDED : null,
  }
  return {
    revision: "1",
    decisions: { ...empty, applies: "now", active: LENT, active_source: "hub", ...(ended ? { lapsed: { name: LENT, reason: "lease_ended" } } : {}), endpoints: [judge] },
    embeddings: { ...empty, active: null, endpoints: [] },
  }
}

/** The hub's models for the node: `hub-judge` lent, `vectors` refused under a name the node uses, and one the hub keeps. */
function hubModels(assigned: string[]) {
  const endpoint = (cls: string, name: string, extra: object = {}) => ({
    class: cls, name, protocol: "openai", model: `${name}-model`, base_url: `https://${name}.example.com/v1`, keyed: true, lendable: true, assigned: assigned.includes(`${cls}/${name}`), ...extra,
  })
  return {
    revision: String(assigned.length),
    managed: true,
    endpoints: [
      endpoint("decisions", LENT),
      endpoint("embeddings", "vectors", { keyed: false }),
      endpoint("decisions", "env-judge", { base_url: undefined, keyed: false, lendable: false, unlendable: "key_unset", reason: KEY_UNSET_REASON }),
    ],
    refused: assigned.includes("embeddings/vectors") ? [{ class: "embeddings", name: "vectors", code: "name_taken" }] : [],
  }
}

/** Lists one paired node whose capabilities are `operations`. */
async function pairNode(page: Page, operations: string[]) {
  await page.route((url) => url.pathname === NODES, (route) => route.fulfill({
    json: [{
      id: GPU, label: "gpu", kind: "remote", online: true, managed: true, no_manage: false, incompatible: false, instances: [], sessions: { total: 0, offline: 0 }, scopes: [],
      created_at: null, last_seen: null, revoked_at: null,
    }],
  }))
  await page.route((url) => url.pathname === `/api/n/${GPU}/manage/capabilities`, (route) => route.fulfill({ json: { version: 1, operations } }))
}

test("a node's Models tab uses a model the hub lends, chooses the hub's models, and says why its class is off once the lease ends", async ({ page }) => {
  let ended = false
  let assigned = [`decisions/${LENT}`]
  const puts: unknown[] = []
  await pairNode(page, ["models.read", "models.write", "models.test"])
  await page.route((url) => url.pathname === GPU_MODELS, (route) => route.fulfill({ json: lentListing(ended), headers: { ETag: '"1"' } }))
  await page.route((url) => url.pathname === GPU_HUB_MODELS, (route) => {
    const request = route.request()
    if (request.method() === "PUT") {
      puts.push(request.postDataJSON())
      assigned = (request.postDataJSON() as { assigned: { class: string; name: string }[] }).assigned.map((held) => `${held.class}/${held.name}`)
    }
    const reply = hubModels(assigned)
    return route.fulfill({ json: reply, headers: { ETag: `"${reply.revision}"` } })
  })
  await signIn(page)
  await page.goto(`/nodes/${GPU}/models`)

  const judge = page.locator(`[data-endpoint="${LENT}"]`)
  await expect(judge.getByTestId("model-in-use")).toBeVisible()
  await expect(judge.getByTestId("model-from-hub")).toHaveText(FROM_HUB)
  await expect(judge.getByTestId("model-key-state")).toContainText(KEY_LABELS.hub)
  await expect(page.getByTestId("models-images")).toHaveCount(0)
  await page.getByTestId("models-add-decisions").click()
  await page.getByTestId("model-preset-custom").click()
  await page.getByTestId("model-model").fill("typed")
  await expect(page.getByTestId("model-model")).not.toHaveAttribute("role", "combobox")
  await page.keyboard.press("Escape")
  await expect(page.getByTestId("model-dialog")).toHaveCount(0)

  const card = page.getByTestId("node-hub-models")
  const row = (endpoint: string) => card.locator(`[data-testid="node-hub-model"][data-endpoint="${endpoint}"]`)
  await expect(row("decisions/env-judge")).toContainText(NEVER_LENT)
  await expect(row("decisions/env-judge").getByRole("checkbox")).toBeDisabled()
  await row("embeddings/vectors").getByRole("checkbox").check()
  await card.getByTestId("save-hub-models").click()
  await expect(card.getByTestId("node-hub-models-saved")).toHaveText(MODELS_ASSIGNMENT_SAVED)
  expect(puts).toEqual([{ assigned: [{ class: "decisions", name: LENT }, { class: "embeddings", name: "vectors", keyless: true }] }])
  await expect(row("embeddings/vectors").getByTestId("node-hub-model-refused")).toHaveText(endpointRefusedBecause("vectors", "name_taken"))

  ended = true
  await row("embeddings/vectors").getByRole("checkbox").uncheck()
  await card.getByTestId("save-hub-models").click()
  await expect(page.getByTestId("models-lapsed-decisions")).toHaveText(LAPSED_NOTICES.lease_ended(LENT))
  await expect(judge).toContainText(LEASE_ENDED)
  await expect(judge.getByTestId("model-key-state")).toContainText(KEY_LABELS.lease_ended)
  await expect(judge.getByTestId("model-chosen-off")).toHaveText(CHOSEN_BUT_OFF)
  await expect(judge.getByTestId("model-in-use")).toHaveCount(0)
})

test("the model field lists what the node's server serves, keeps a typed name, and says why a list failed", async ({ page }) => {
  const local = { name: "local", protocol: "openai", base_url: "http://127.0.0.1:11434/v1", model: "nomic-embed-text", dimensions: 512, key: "none", allow_http: false, preset: null, source: "own", problem: null }
  const empty = { protocols: ["openai"], presets: [], applies: "now", active: null, endpoints: [] }
  const asked: unknown[] = []
  const saved: unknown[] = []
  let failing = true
  await pairNode(page, ["models.read", "models.write", "models.test", "models.available"])
  await page.route((url) => url.pathname === GPU_MODELS, (route) => route.fulfill({ json: { revision: "1", decisions: empty, embeddings: { ...empty, endpoints: [local] } } }))
  await page.route((url) => url.pathname === `${GPU_LOCAL}/available`, (route) => {
    asked.push(route.request().postDataJSON())
    return route.fulfill({ json: failing ? { outcome: "failed", reason: LIST_REASON } : { outcome: "listed", models: [{ id: "embed-large", suggested: true, widths: [256, 1024] }, { id: "chat-small", suggested: false, widths: [] }] } })
  })
  await page.route((url) => url.pathname === GPU_LOCAL, (route) => {
    saved.push(route.request().postDataJSON())
    return route.fulfill({ json: { revision: "2", added: false, active: false, applies: "now" } })
  })
  await signIn(page)
  await page.goto(`/nodes/${GPU}/models`)
  const dialog = page.getByTestId("model-dialog")
  const field = dialog.getByTestId("model-model")
  const edit = async () => {
    await page.locator('[data-endpoint="local"]').getByTestId("model-menu").click()
    await page.getByTestId("model-edit").click()
  }

  await edit()
  await expect(dialog).toBeVisible()
  expect(asked).toEqual([])
  await field.click()
  await expect(dialog).toContainText(LIST_REASON)
  failing = false
  await dialog.getByTestId("model-list-retry").click()
  await expect(dialog.getByTestId("model-list-retry")).toHaveCount(0)
  await field.click()
  await expect(dialog.getByRole("option")).toHaveText([/^embed-large/, "chat-small"])
  await page.keyboard.press("Escape")
  await expect(dialog.getByRole("listbox")).toHaveCount(0)
  await expect(dialog).toBeVisible()
  await field.press("ArrowDown")
  await field.press("Enter")
  await expect(field).toHaveValue("embed-large")
  await expect(dialog.getByTestId("model-dimensions")).toHaveValue("")
  await dialog.getByTestId("model-dimensions").click()
  await dialog.getByRole("option", { name: "1024" }).click()
  await dialog.getByTestId("model-save").click()
  await expect(dialog).toHaveCount(0)

  await edit()
  await field.fill("my-own-model")
  await dialog.getByTestId("model-save").click()
  await expect(dialog).toHaveCount(0)

  const draft = { protocol: "openai", base_url: local.base_url }
  expect(asked).toEqual([{ ...draft, model: "" }, { ...draft, model: "" }, { ...draft, model: "" }])
  expect(saved).toEqual([{ ...draft, model: "embed-large", dimensions: 1024 }, { ...draft, model: "my-own-model", dimensions: 512 }])
})

test("the image model section picks a model its services list, and hands the choice back", async ({ page }) => {
  const empty = { protocols: ["openai"], presets: [], applies: "now", active: null, endpoints: [] }
  const sunburst = { model: "openai/sunburst", label: "Sunburst", backend: "OpenAI", price: "$0.04 an image", login_hint: null }
  const flux = { model: "bfl/flux", label: "FLUX", backend: "Black Forest Labs", price: null, login_hint: "Set BFL_API_KEY" }
  const found = { model: "openai/found", label: "found-e2e", backend: "OpenAI", price: null, login_hint: null }
  const failure = { backend: "xAI", reason: "could not reach the server" }
  const picks: (string | null)[] = []
  let finds = 0
  await pairNode(page, ["models.read", "image_models.read", "image_models.write"])
  await page.route((url) => url.pathname === GPU_MODELS, (route) => route.fulfill({ json: { revision: "1", decisions: empty, embeddings: empty } }))
  await page.route((url) => url.pathname === GPU_IMAGES, (route) => {
    if (route.request().method() === "PUT") picks.push((route.request().postDataJSON() as { model: string | null }).model)
    const picked = picks.at(-1) ?? null
    return route.fulfill({ json: { picked, in_use: picked === null ? { model: sunburst.model, source: "automatic" } : { model: picked, source: "picked" }, choices: [sunburst, flux] } })
  })
  await page.route((url) => url.pathname === `${GPU_IMAGES}/available`, (route) => {
    finds++
    return route.fulfill({ json: { choices: [found], failures: [failure] } })
  })
  await signIn(page)
  await page.goto(`/nodes/${GPU}/models`)

  const section = page.getByTestId("models-images")
  const field = section.getByTestId("image-model-field")
  const inUse = section.getByTestId("image-model-in-use")
  await expect(inUse).toContainText(IMAGE_SOURCES.automatic)
  await expect(field).toHaveValue(DEFAULT_IMAGE)
  expect(finds).toBe(0)
  await field.click()
  await expect(section.getByRole("group", { name: "OpenAI" }).getByRole("option")).toHaveText([/^Sunburst/, found.label])
  await expect(section.getByRole("option", { name: "FLUX" })).toContainText(flux.login_hint)
  await expect(section.getByTestId("image-model-status")).toHaveText(imagesNotListed(failure.backend, failure.reason))
  await field.pressSequentially("found")
  await field.press("Enter")
  await expect(field).toHaveValue(found.label)
  await expect(inUse).toContainText(IMAGE_SOURCES.picked)
  await field.click()
  await section.getByRole("option", { name: DEFAULT_IMAGE }).first().click()
  await expect(field).toHaveValue(DEFAULT_IMAGE)
  expect(picks).toEqual([found.model, null])
  expect(finds).toBe(1)
})
