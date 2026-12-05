import { expect, test, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { ASSIGNMENT_SAVED } from "../client/src/headless/use-hub-accounts"
import { LEND_ONLY } from "../client/src/accounts/usage"
import { HUB_ACCOUNT_WORDS, hubOwnAccountsFailed, LENT_TO_NONE, NEVER_LENT, NO_READING, sendsTo } from "../client/src/hub-accounts/text"
import { openServerPage } from "./settings"

const exec = promisify(execFile)
const NODES = "/api/nodes"
const GPU = "g".repeat(43)
const GPU_HUB_ACCOUNTS = `/api/nodes/${GPU}/hub-accounts`
const GPU_ACCOUNTS = `/api/n/${GPU}/manage/accounts`
const GPU_REFRESH = `${GPU_ACCOUNTS}/refresh`
const FLEET_REFRESH = "/api/hub-accounts/refresh"
const ACCEPTED = 202
const API_KEY = "sk-e2e-canary-hub-vault-7731"
const WARNING = "Sharing one consumer subscription across machines may break the provider's terms."
const REVISION = 7
const THRESHOLDS = { switch_below: 5, prefer_below: 20 }
const LENT_URL = "https://vectors.example.com/v1"
const HUB_ENDPOINTS = `[embeddings.e2e-vectors]
protocol = "openai"
base_url = "${LENT_URL}"
model = "nomic-e2e"

[embeddings.e2e-secret-vectors]
protocol = "openai"
base_url = "{env:E2E_SECRET_VECTORS_URL}"
model = "nomic-e2e"
`
const REFERENCE_REASON = "Its base URL or model reads a variable or a file, which never leaves the hub"

async function signIn(page: Page) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
}

test("an API key login from the browser lands in the hub's vault, and the key never comes back", async ({ page }) => {
  const answers: Promise<string>[] = []
  let refreshes = 0
  page.on("request", (request) => {
    if (request.method() === "POST" && new URL(request.url()).pathname === FLEET_REFRESH) refreshes++
  })
  page.on("response", (response) => {
    const json = response.headers()["content-type"]?.startsWith("application/json") ?? false
    if (json && new URL(response.url()).pathname.startsWith("/api/")) answers.push(response.text().catch(() => ""))
  })
  await signIn(page)
  const main = await openServerPage(page, "nodes")
  await page.getByTestId("fleet-page-accounts").click()
  await expect(main.getByRole("heading", { level: 1, name: "Accounts", exact: true })).toBeVisible()
  await expect.poll(() => refreshes).toBe(1)

  await main.getByTestId("hub-sign-in").click()
  const dialog = page.getByTestId("hub-login")
  await dialog.getByTestId("login-openai-api_key").click()
  await dialog.getByTestId("login-secret").fill(API_KEY)
  await dialog.getByTestId("login-submit").click()
  await expect(dialog.getByTestId("login-done")).toBeVisible()
  await dialog.getByTestId("login-close").click()

  const openai = main.getByRole("region", { name: "OpenAI", exact: true })
  await expect(openai.getByTestId("hub-account")).toHaveCount(1)
  await expect(openai.getByTestId("hub-account")).toContainText("API key")

  const bodies = await Promise.all(answers)
  expect(bodies.some((body) => body.includes(API_KEY))).toBe(false)
  const kept = await page.evaluate(() => JSON.stringify([{ ...localStorage }, { ...sessionStorage }]))
  expect(kept.includes(API_KEY)).toBe(false)
})

test("the hub lists the models of its own providers.toml, and shows why one that reads a variable stays on the hub", async ({ page }) => {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const providers = join(runtime.env.XDG_CONFIG_HOME, runtime.env.CAUDRA_NAMESPACE, "providers.toml")
  const written = await readFile(providers, "utf8")
  try {
    await writeFile(providers, `${written}\n${HUB_ENDPOINTS}`)
    await signIn(page)
    const main = await openServerPage(page, "nodes")
    await page.getByTestId("fleet-page-accounts").click()

    const models = main.getByTestId("hub-models")
    const lent = models.locator('[data-endpoint="embeddings/e2e-vectors"]')
    await expect(lent).toContainText(LENT_TO_NONE)
    await expect(lent.getByTestId("hub-model-base-url")).toContainText(sendsTo(LENT_URL))
    const kept = models.locator('[data-endpoint="embeddings/e2e-secret-vectors"]')
    await expect(kept).toContainText(NEVER_LENT)
    await expect(kept).toContainText(REFERENCE_REASON)
    await expect(kept.getByTestId("hub-model-base-url")).toHaveCount(0)
  } finally {
    await writeFile(providers, written)
  }
})

test("a node's Accounts page chooses the hub accounts it may borrow, against the list it read", async ({ page }) => {
  const puts: { ifMatch: string | undefined; body: unknown }[] = []
  let assigned: { provider: string; account: string }[] = []
  let revision = REVISION
  const listing = () => ({
    revision: String(revision),
    managed: true,
    accounts: [
      { provider: "anthropic", account: "work", kind: "subscription", leasable: true, assigned: assigned.some((held) => held.account === "work"), shared_with: 1, ...THRESHOLDS, ...(assigned.some((held) => held.account === "work") ? { warning: WARNING } : {}) },
      { provider: "openai", account: "key", kind: "api_key", leasable: true, assigned: assigned.some((held) => held.account === "key"), shared_with: 0, ...THRESHOLDS },
    ],
  })
  await page.route((url) => url.pathname === NODES, (route) => route.fulfill({
    json: [{
      id: GPU, label: "gpu", kind: "remote", online: true, managed: true, no_manage: false, incompatible: false, instances: [], sessions: { total: 0, offline: 0 }, scopes: [],
      created_at: null, last_seen: null, revoked_at: null,
    }],
  }))
  let nodeRefreshes = 0
  await page.route((url) => url.pathname === GPU_ACCOUNTS, (route) => route.fulfill({ json: { providers: [] } }))
  await page.route((url) => url.pathname === GPU_REFRESH, (route) => {
    nodeRefreshes++
    return route.fulfill({ status: ACCEPTED })
  })
  await page.route((url) => url.pathname === GPU_HUB_ACCOUNTS, (route) => {
    const request = route.request()
    if (request.method() === "PUT") {
      puts.push({ ifMatch: request.headers()["if-match"], body: request.postDataJSON() })
      assigned = (request.postDataJSON() as { assigned: typeof assigned }).assigned
      revision += 1
    }
    return route.fulfill({ json: listing(), headers: { ETag: `"${revision}"` } })
  })
  await signIn(page)
  const main = await openServerPage(page, "nodes")
  await main.getByTestId("node-card").filter({ hasText: "gpu" }).getByRole("button", { name: "gpu", exact: true }).click()
  await main.getByTestId("node-section-accounts").click()
  await expect.poll(() => nodeRefreshes).toBe(1)

  const form = main.getByTestId("node-hub-accounts")
  await form.locator('[data-account="anthropic/work"]').check()
  await form.getByTestId("save-hub-accounts").click()

  await expect(form.getByTestId("node-hub-accounts-saved")).toHaveText(ASSIGNMENT_SAVED)
  await expect(form.getByTestId("node-hub-accounts-warning")).toHaveText(WARNING)
  expect(puts).toEqual([{ ifMatch: `"${REVISION}"`, body: { assigned: [{ provider: "anthropic", account: "work" }] } }])
  await expect(form.locator('[data-account="anthropic/work"]')).toBeChecked()
})

const NAS = "n".repeat(43)
const LAB = "l".repeat(43)
const linkedNode = (id: string, label: string, online: boolean) => ({
  id, label, kind: "remote", online, managed: true, no_manage: false, incompatible: false, instances: [], sessions: { total: 0, offline: 0 }, scopes: [],
  created_at: null, last_seen: null, revoked_at: null,
})
const WORK = { provider: "openai", account: "key" }
const COPILOT = { provider: "copilot", account: "work" }

/** Serves the hub's accounts page with one account, `listed` beside who holds it, and answers each Manage nodes save
 * as the hub would, keeping what each save sent. */
async function serveAssignments(page: Page, account: { provider: string; account: string }, listed: Record<string, unknown>, holders: Set<string>) {
  const posts: { ifMatch: string | undefined; body: unknown }[] = []
  let revision = REVISION
  const holding = (node: string, label: string, managed = true) => ({ node, label, managed, accounts: holders.has(node) ? [account] : [], endpoints: [] })
  const listing = () => ({ revision: String(revision), nodes: [holding(GPU, "gpu"), holding(NAS, "nas"), holding(LAB, "lab", false)] })
  await page.route((url) => url.pathname === NODES, (route) => route.fulfill({ json: [linkedNode(GPU, "gpu", true), linkedNode(NAS, "nas", false), linkedNode(LAB, "lab", true)] }))
  await page.route((url) => url.pathname === "/api/hub-accounts", (route) => route.fulfill({
    json: { accounts: [{ ...account, ...listed, nodes: [...holders], readings: [], ...THRESHOLDS }], refreshing: false },
  }))
  await page.route((url) => url.pathname === "/api/hub-assignments", (route) => {
    const request = route.request()
    if (request.method() !== "POST") return route.fulfill({ json: listing(), headers: { ETag: `"${revision}"` } })
    const body = request.postDataJSON() as { changes: { resource: unknown; add: { node: string }[]; remove: { node: string }[] }[] }
    posts.push({ ifMatch: request.headers()["if-match"], body })
    const results = body.changes.flatMap(({ resource, add, remove }) => [
      ...add.map(({ node }) => (holders.add(node), { resource, node, outcome: "assigned" })),
      ...remove.map(({ node }) => (holders.delete(node), { resource, node, outcome: "removed" })),
    ])
    revision += 1
    return route.fulfill({ json: { ...listing(), results }, headers: { ETag: `"${revision}"` } })
  })
  return posts
}

test("Manage nodes gives one account to two nodes in one save, then takes it off one", async ({ page }) => {
  const holders = new Set<string>()
  const posts = await serveAssignments(page, WORK, { kind: "api_key", leasable: true }, holders)
  await signIn(page)
  const main = await openServerPage(page, "nodes")
  await page.getByTestId("fleet-page-accounts").click()
  const card = main.getByTestId("hub-account")
  const resource = { kind: "account", ...WORK, keyless: false }

  await card.getByTestId("manage-nodes").click()
  const dialog = page.getByTestId("manage-nodes-dialog")
  await expect(dialog.locator('[data-node="' + LAB + '"]').getByRole("checkbox")).toBeDisabled()
  await dialog.getByRole("checkbox", { name: "gpu" }).check()
  await dialog.getByRole("checkbox", { name: "nas" }).check()
  await dialog.getByTestId("manage-nodes-review").click()
  await expect(dialog.getByTestId("manage-nodes-adds")).toContainText("nas")
  await dialog.getByTestId("manage-nodes-save").click()
  await expect(dialog.getByTestId("manage-nodes-summary")).toHaveText("2 assigned")
  await dialog.getByTestId("manage-nodes-done").click()
  await expect(card).toContainText("Lent to gpu, nas")
  await expect(card.getByTestId("manage-nodes")).toBeFocused()

  await card.getByTestId("manage-nodes").click()
  await dialog.getByRole("checkbox", { name: "nas" }).uncheck()
  await dialog.getByTestId("manage-nodes-review").click()
  await dialog.getByTestId("manage-nodes-save").click()
  await expect(dialog.getByTestId("manage-nodes-summary")).toHaveText("1 removed")

  expect(posts).toEqual([
    { ifMatch: `"${REVISION}"`, body: { changes: [{ resource, add: [{ node: GPU }, { node: NAS }], remove: [] }] } },
    { ifMatch: `"${REVISION + 1}"`, body: { changes: [{ resource, add: [], remove: [{ node: NAS }] }] } },
  ])
})

test("taking the last node off an account this server cannot lend keeps the results open and returns focus", async ({ page }) => {
  await serveAssignments(page, COPILOT, { kind: "subscription", leasable: false, unlendable: "token_origin" }, new Set([GPU]))
  await signIn(page)
  const main = await openServerPage(page, "nodes")
  await page.getByTestId("fleet-page-accounts").click()
  const card = main.getByTestId("hub-account")

  await expect(card).toContainText(NO_READING)
  await card.getByTestId("manage-nodes").click()
  const dialog = page.getByTestId("manage-nodes-dialog")
  await expect(dialog.getByRole("checkbox", { name: "nas" })).toHaveCount(0)
  await dialog.getByRole("checkbox", { name: "gpu" }).uncheck()
  await dialog.getByTestId("manage-nodes-review").click()
  const reloaded = page.waitForResponse((response) => new URL(response.url()).pathname === "/api/hub-accounts")
  await dialog.getByTestId("manage-nodes-save").click()

  await reloaded
  await expect(dialog.getByTestId("manage-nodes-summary")).toHaveText("1 removed")
  await dialog.getByTestId("manage-nodes-done").click()
  await expect(card).not.toContainText(NO_READING)
  await expect(card.getByTestId("manage-nodes")).toBeFocused()
})

const SELF_ACCOUNTS = "/api/n/self/manage/accounts"
const OWN_REVISION = "own-1"
const OWN_READ_FAILED = "The hub's own accounts could not be read."

test("an account the hub only lends is unchecked on This hub, says Lend only, and checking it saves the hub's own list", async ({ page }) => {
  let lendOnly = true
  const patches: { ifMatch: string | undefined; body: unknown }[] = []
  await serveAssignments(page, WORK, { kind: "api_key", leasable: true, get lend_only() { return lendOnly } }, new Set([GPU]))
  const own = () => ({
    revision: OWN_REVISION,
    across: [],
    providers: [{
      provider: WORK.provider, name: "OpenAI", auto: true, overridden: false, ...THRESHOLDS,
      accounts: [{
        name: WORK.account, kind: "api_key", state: "healthy", pinned: false, fallback: false, plan: null, left_percent: null, windows: [],
        observed_at: null, reading_age_secs: null, rate_limited_until: null, orderable: true, lend_only: lendOnly, takes_lend_only: true,
      }],
    }],
  })
  await page.route((url) => url.pathname === SELF_ACCOUNTS, (route) => route.fulfill({ json: own() }))
  await page.route((url) => url.pathname === `${SELF_ACCOUNTS}/${WORK.provider}`, (route) => {
    const request = route.request()
    patches.push({ ifMatch: request.headers()["if-match"], body: request.postDataJSON() })
    lendOnly = false
    return route.fulfill({ json: { revision: "own-2", applies: "now" } })
  })
  await signIn(page)
  const main = await openServerPage(page, "nodes")
  await page.getByTestId("fleet-page-accounts").click()
  const card = main.getByTestId("hub-account")

  await expect(card.getByTestId("hub-account-lend-only")).toHaveText(LEND_ONLY)
  await card.getByTestId("manage-nodes").click()
  const dialog = page.getByTestId("manage-nodes-dialog")
  const hub = dialog.getByTestId("manage-nodes-hub").getByRole("checkbox")
  await expect(hub).not.toBeChecked()
  await hub.check()
  await dialog.getByTestId("manage-nodes-review").click()
  await expect(dialog.getByTestId("manage-nodes-hub-change")).toHaveText(HUB_ACCOUNT_WORDS.review.on)
  await dialog.getByTestId("manage-nodes-save").click()
  await expect(dialog.getByTestId("manage-nodes-hub-result")).toHaveAttribute("data-outcome", "on")
  await dialog.getByTestId("manage-nodes-done").click()

  await expect(card.getByTestId("hub-account-lend-only")).toHaveCount(0)
  expect(patches).toEqual([{ ifMatch: `"${OWN_REVISION}"`, body: { lend_only: { [WORK.account]: false } } }])
})

test("a failed read of which accounts the hub uses says why, and Refresh reads it again", async ({ page }) => {
  let failing = true
  await serveAssignments(page, WORK, { kind: "api_key", leasable: true }, new Set([GPU]))
  await page.route((url) => url.pathname === SELF_ACCOUNTS, (route) => (failing
    ? route.fulfill({ status: 500, json: { error: OWN_READ_FAILED } })
    : route.fulfill({ json: { revision: OWN_REVISION, across: [], providers: [] } })))
  await signIn(page)
  const main = await openServerPage(page, "nodes")
  await page.getByTestId("fleet-page-accounts").click()

  await expect(main.getByTestId("hub-own-accounts-failed")).toHaveText(hubOwnAccountsFailed(OWN_READ_FAILED))
  failing = false
  await main.getByTestId("hub-accounts-refresh").click()
  await expect(main.getByTestId("hub-own-accounts-failed")).toHaveCount(0)
})
