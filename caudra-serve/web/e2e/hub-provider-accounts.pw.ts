import { expect, test, type Page, type Response } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { ASSIGNMENT_SAVED } from "../client/src/headless/use-hub-provider-accounts"
import { LEND_ONLY } from "../client/src/provider-accounts/usage"
import { HUB_PROVIDER_ACCOUNT_WORDS, hubOwnProviderAccountsFailed, NEVER_LENT, NO_READING, sendsTo, SIGN_IN_REFUSED, signedInAgainAs, usedBy } from "../client/src/hub-provider-accounts/text"
import { testNodeId } from "../client/src/test/ids"
import { openServerPage } from "./settings"

const exec = promisify(execFile)
const NODES = "/api/nodes"
const GPU = testNodeId("gpu")
const GPU_HUB_PROVIDER_ACCOUNTS = `/api/nodes/${GPU}/hub-provider-accounts`
const GPU_PROVIDER_ACCOUNTS = `/api/n/${GPU}/manage/provider-accounts`
const GPU_REFRESH = `${GPU_PROVIDER_ACCOUNTS}/refresh`
const FLEET_REFRESH = "/api/hub-provider-accounts/refresh"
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
  const body = async (response: Response | null) => response?.headers()["content-type"]?.startsWith("application/json") ? response.text() : ""
  page.on("requestfinished", (request) => {
    if (new URL(request.url()).pathname.startsWith("/api/")) answers.push(request.response().then(body).catch(() => ""))
  })
  await signIn(page)
  const main = await openServerPage(page, "nodes")
  await page.getByTestId("fleet-page-providers").click()
  await expect(main.getByRole("heading", { level: 1, name: "Providers", exact: true })).toBeVisible()
  await expect.poll(() => refreshes).toBe(1)

  await main.getByTestId("hub-sign-in").click()
  const dialog = page.getByTestId("hub-login")
  await dialog.getByTestId("login-openai-api_key").click()
  await dialog.getByTestId("login-secret").fill(API_KEY)
  await dialog.getByTestId("login-submit").click()
  await expect(dialog.getByTestId("login-done")).toBeVisible()
  await dialog.getByTestId("login-close").click()

  const openai = main.getByRole("region", { name: "OpenAI", exact: true })
  await expect(openai.getByTestId("hub-provider-account")).toHaveCount(1)
  await expect(openai.getByTestId("hub-provider-account")).toContainText("API key")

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
    await page.getByTestId("fleet-page-providers").click()

    const models = main.getByTestId("hub-models")
    const lent = models.locator('[data-endpoint="embeddings/e2e-vectors"]')
    await expect(lent).toContainText(usedBy(false, []))
    await expect(lent.getByTestId("hub-model-base-url")).toContainText(sendsTo(LENT_URL))
    const kept = models.locator('[data-endpoint="embeddings/e2e-secret-vectors"]')
    await expect(kept).toContainText(NEVER_LENT)
    await expect(kept).toContainText(REFERENCE_REASON)
    await expect(kept.getByTestId("hub-model-base-url")).toHaveCount(0)
  } finally {
    await writeFile(providers, written)
  }
})

test("a node's Providers page chooses the hub accounts it may borrow, against the list it read", async ({ page }) => {
  const puts: { ifMatch: string | undefined; body: unknown }[] = []
  let assigned: { provider: string; provider_account: string }[] = []
  let revision = REVISION
  const listing = () => ({
    revision: String(revision),
    managed: true,
    provider_accounts: [
      { provider: "anthropic", provider_name: "Anthropic", provider_account: "work", kind: "subscription", leasable: true, assigned: assigned.some((held) => held.provider_account === "work"), shared_with: 1, ...THRESHOLDS, ...(assigned.some((held) => held.provider_account === "work") ? { warning: WARNING } : {}) },
      { provider: "openai", provider_name: "OpenAI", provider_account: "key", kind: "api_key", leasable: true, assigned: assigned.some((held) => held.provider_account === "key"), shared_with: 0, ...THRESHOLDS },
    ],
  })
  await page.route((url) => url.pathname === NODES, (route) => route.fulfill({
    json: [{
      id: GPU, label: "gpu", kind: "remote", online: true, managed: true, no_manage: false, incompatible: false, instances: [], sessions: { total: 0, offline: 0 }, scopes: [],
      created_at: null, last_seen: null, revoked_at: null,
    }],
  }))
  let nodeRefreshes = 0
  await page.route((url) => url.pathname === GPU_PROVIDER_ACCOUNTS, (route) => route.fulfill({ json: { providers: [] } }))
  await page.route((url) => url.pathname === GPU_REFRESH, (route) => {
    nodeRefreshes++
    return route.fulfill({ status: ACCEPTED })
  })
  await page.route((url) => url.pathname === GPU_HUB_PROVIDER_ACCOUNTS, (route) => {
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
  await main.getByTestId("node-section-providers").click()
  await expect.poll(() => nodeRefreshes).toBe(1)

  const form = main.getByTestId("node-hub-provider-accounts")
  await form.locator('[data-provider-account="anthropic/work"]').check()
  await form.getByTestId("save-hub-provider-accounts").click()

  await expect(form.getByTestId("node-hub-provider-accounts-saved")).toHaveText(ASSIGNMENT_SAVED)
  await expect(form.getByTestId("node-hub-provider-accounts-warning")).toHaveText(WARNING)
  expect(puts).toEqual([{ ifMatch: `"${REVISION}"`, body: { assigned: [{ provider: "anthropic", provider_account: "work" }] } }])
  await expect(form.locator('[data-provider-account="anthropic/work"]')).toBeChecked()
})

const NAS = testNodeId("nas")
const LAB = testNodeId("lab")
const linkedNode = (id: string, label: string, online: boolean) => ({
  id, label, kind: "remote", online, managed: true, no_manage: false, incompatible: false, instances: [], sessions: { total: 0, offline: 0 }, scopes: [],
  created_at: null, last_seen: null, revoked_at: null,
})
const WORK = { provider: "openai", provider_account: "key" }
const COPILOT = { provider: "copilot", provider_account: "work" }
const PROVIDER_NAMES: Record<string, string> = { anthropic: "Anthropic", openai: "OpenAI", copilot: "Copilot" }

/** Serves the hub's accounts page with one account, `listed` beside who holds it, and answers each Manage nodes save
 * as the hub would, keeping what each save sent. */
async function serveAssignments(page: Page, providerAccount: { provider: string; provider_account: string }, listed: Record<string, unknown>, holders: Set<string>) {
  const posts: { ifMatch: string | undefined; body: unknown }[] = []
  let revision = REVISION
  const holding = (node: string, label: string, managed = true) => ({ node, label, managed, provider_accounts: holders.has(node) ? [providerAccount] : [], endpoints: [] })
  const listing = () => ({ revision: String(revision), nodes: [holding(GPU, "gpu"), holding(NAS, "nas"), holding(LAB, "lab", false)] })
  await page.route((url) => url.pathname === NODES, (route) => route.fulfill({ json: [linkedNode(GPU, "gpu", true), linkedNode(NAS, "nas", false), linkedNode(LAB, "lab", true)] }))
  await page.route((url) => url.pathname === "/api/hub-provider-accounts", (route) => route.fulfill({
    json: { provider_accounts: [{ ...providerAccount, provider_name: PROVIDER_NAMES[providerAccount.provider], ...listed, nodes: [...holders], readings: [], ...THRESHOLDS }], refreshing: false },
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
  await page.getByTestId("fleet-page-providers").click()
  const card = main.getByTestId("hub-provider-account")
  const resource = { kind: "provider_account", ...WORK, keyless: false }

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
  await expect(card).toContainText(usedBy(true, ["gpu", "nas"]))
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
  await page.getByTestId("fleet-page-providers").click()
  const card = main.getByTestId("hub-provider-account")

  await expect(card).toContainText(NO_READING)
  await card.getByTestId("manage-nodes").click()
  const dialog = page.getByTestId("manage-nodes-dialog")
  await expect(dialog.getByRole("checkbox", { name: "nas" })).toHaveCount(0)
  await dialog.getByRole("checkbox", { name: "gpu" }).uncheck()
  await dialog.getByTestId("manage-nodes-review").click()
  const reloaded = page.waitForResponse((response) => new URL(response.url()).pathname === "/api/hub-provider-accounts")
  await dialog.getByTestId("manage-nodes-save").click()

  await reloaded
  await expect(dialog.getByTestId("manage-nodes-summary")).toHaveText("1 removed")
  await dialog.getByTestId("manage-nodes-done").click()
  await expect(card).not.toContainText(NO_READING)
  await expect(card.getByTestId("manage-nodes")).toBeFocused()
})

const SIGN_IN_FAILED = "The provider refused the account's sign-in. Sign in to it again on this server."
const LOGINS = "/api/n/self/manage/logins"
const CREATED = 201

test("an account whose sign-in was refused is signed in to again from its card, and stays the only account", async ({ page }) => {
  const account = { provider: "anthropic", provider_account: "work" }
  const login = { id: "login-1", provider: account.provider, challenge: { kind: "paste", authorize_url: "https://example.invalid/authorize" } }
  const begun: unknown[] = []
  let signed = false
  await serveAssignments(page, account, {
    kind: "subscription", leasable: true,
    get hub_reading() {
      return signed ? { state: "read", reading: false, stale: false, observed_at_ms: Date.now(), windows: [] } : { state: "failed", reading: false, reason: SIGN_IN_FAILED, sign_in_refused: true }
    },
  }, new Set())
  await page.route((url) => url.pathname === LOGINS, (route) => {
    begun.push(route.request().postDataJSON())
    return route.fulfill({ status: CREATED, json: { ...login, state: "pending" } })
  })
  await page.route((url) => url.pathname === `${LOGINS}/${login.id}/finish`, (route) => {
    signed = true
    return route.fulfill({ json: { ...login, state: "done", provider_account: account.provider_account } })
  })
  await signIn(page)
  const main = await openServerPage(page, "nodes")
  await page.getByTestId("fleet-page-providers").click()
  const card = main.getByTestId("hub-provider-account")
  await expect(card.getByTestId("hub-provider-account-sign-in-refused")).toHaveText(SIGN_IN_REFUSED)

  await card.getByTestId("sign-in-again").click()
  const dialog = page.getByTestId("hub-login")
  await dialog.getByTestId("login-secret").fill("code")
  await dialog.getByTestId("login-submit").click()
  await expect(dialog.getByTestId("login-done")).toHaveText(signedInAgainAs(account.provider_account))
  await dialog.getByTestId("login-close").click()

  await expect(card).toHaveCount(1)
  await expect(card.getByTestId("hub-provider-account-sign-in-refused")).toHaveCount(0)
  await expect(card.getByTestId("sign-in-again")).toBeFocused()
  expect(begun).toEqual([{ provider: account.provider, method: "subscription", notice_accepted: false, provider_account: account.provider_account }])
})

const SELF_PROVIDER_ACCOUNTS = "/api/n/self/manage/provider-accounts"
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
        name: WORK.provider_account, kind: "api_key", state: "healthy", pinned: false, fallback: false, plan: null, left_percent: null, windows: [],
        observed_at: null, reading_age_secs: null, rate_limited_until: null, orderable: true, lend_only: lendOnly, takes_lend_only: true,
      }],
    }],
  })
  await page.route((url) => url.pathname === SELF_PROVIDER_ACCOUNTS, (route) => route.fulfill({ json: own() }))
  await page.route((url) => url.pathname === `${SELF_PROVIDER_ACCOUNTS}/${WORK.provider}`, (route) => {
    const request = route.request()
    patches.push({ ifMatch: request.headers()["if-match"], body: request.postDataJSON() })
    lendOnly = false
    return route.fulfill({ json: { revision: "own-2", applies: "now" } })
  })
  await signIn(page)
  const main = await openServerPage(page, "nodes")
  await page.getByTestId("fleet-page-providers").click()
  const card = main.getByTestId("hub-provider-account")

  await expect(card.getByTestId("hub-provider-account-lend-only")).toHaveText(LEND_ONLY)
  await card.getByTestId("manage-nodes").click()
  const dialog = page.getByTestId("manage-nodes-dialog")
  const hub = dialog.getByTestId("manage-nodes-hub").getByRole("checkbox")
  await expect(hub).not.toBeChecked()
  await hub.check()
  await dialog.getByTestId("manage-nodes-review").click()
  await expect(dialog.getByTestId("manage-nodes-hub-change")).toHaveText(HUB_PROVIDER_ACCOUNT_WORDS.review.on)
  await dialog.getByTestId("manage-nodes-save").click()
  await expect(dialog.getByTestId("manage-nodes-hub-result")).toHaveAttribute("data-outcome", "on")
  await dialog.getByTestId("manage-nodes-done").click()

  await expect(card.getByTestId("hub-provider-account-lend-only")).toHaveCount(0)
  expect(patches).toEqual([{ ifMatch: `"${OWN_REVISION}"`, body: { lend_only: { [WORK.provider_account]: false } } }])
})

test("a failed read of which accounts the hub uses says why, and Refresh reads it again", async ({ page }) => {
  let failing = true
  await serveAssignments(page, WORK, { kind: "api_key", leasable: true }, new Set([GPU]))
  await page.route((url) => url.pathname === SELF_PROVIDER_ACCOUNTS, (route) => (failing
    ? route.fulfill({ status: 500, json: { error: OWN_READ_FAILED } })
    : route.fulfill({ json: { revision: OWN_REVISION, across: [], providers: [] } })))
  await signIn(page)
  const main = await openServerPage(page, "nodes")
  await page.getByTestId("fleet-page-providers").click()

  await expect(main.getByTestId("hub-own-provider-accounts-failed")).toHaveText(hubOwnProviderAccountsFailed(OWN_READ_FAILED))
  failing = false
  await main.getByTestId("hub-provider-accounts-refresh").click()
  await expect(main.getByTestId("hub-own-provider-accounts-failed")).toHaveCount(0)
})
