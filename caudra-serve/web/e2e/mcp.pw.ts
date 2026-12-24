import { expect, test, type Page, type Request } from "@playwright/test"
import { execFile } from "node:child_process"
import { once } from "node:events"
import { readFile, rm } from "node:fs/promises"
import { createServer, type Server } from "node:http"
import { join } from "node:path"
import { promisify } from "node:util"

import { SELF_NODE } from "../client/src/lib/node"
import { testNodeId } from "../client/src/test/ids"
import { authPath, mcpPath, serverPath } from "../client/src/mcp-servers/api"
import { usedBy } from "../client/src/hub-provider-accounts/text"
import { EDIT, HUB_MCP_WORDS, HUB_REMOVE_DETAIL, NODES_ONLY, REMOVE, SHARED_IDENTITY, SIGN_OUT, SIGNED_IN, STDIO_RUNS_HERE, timeoutText, unlendableText } from "../client/src/mcp-servers/text"
import { loggedSince } from "./actions"
import { openServerPage } from "./settings"

const exec = promisify(execFile)
const NODES = "/api/nodes"
const HUB_MCP = "/api/hub-mcp"
const HUB_ASSIGNMENTS = "/api/hub-assignments"
const TOKEN_PATH = "/token"
const MCP_PATH = "/mcp"
const HEADER_CANARY = "e2e-header-canary-5521"
const ACCESS_CANARY = "e2e-access-canary-9043"
const CODE = "e2e-code"
const CLIENT_ID = "e2e-client"
const REVISION = 3
const GPU = testNodeId("gpu")
const NAS = testNodeId("nas")
const LAB = testNodeId("lab")

interface Runtime { binary: string; env: Record<string, string>; project: string }

async function runtime(): Promise<Runtime> {
  return JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
}

async function signIn(page: Page) {
  const { binary, env, project } = await runtime()
  const { stdout } = await exec(binary, ["serve"], { env, cwd: project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
}

/** The node's global mcp.toml, which each test leaves as it found it: absent. */
async function globalMcp(): Promise<string> {
  const { env } = await runtime()
  return join(env.XDG_CONFIG_HOME, env.CAUDRA_NAMESPACE, "mcp.toml")
}

async function openNodeMcp(page: Page) {
  await page.goto("/nodes/self")
  const main = page.getByRole("main")
  await page.getByTestId("node-section-mcp").click()
  await expect(page.getByTestId("node-section-mcp")).toHaveAttribute("aria-current", "page")
  await expect(main.getByTestId("mcp-own")).toBeVisible()
  return main
}

interface Answer { method: string; path: string; body: string }

/** Keeps every JSON answer from `/api` from now on, to check no secret came back. A body that cannot be read fails
 * the test rather than passing unexamined. It reads each once the request finished: reading one that a navigation cut
 * off never settles. */
function answers(page: Page): () => Promise<Answer[]> {
  const kept: Promise<Answer[]>[] = []
  const answer = async (request: Request, path: string): Promise<Answer[]> => {
    const response = await request.response()
    const json = response?.headers()["content-type"]?.startsWith("application/json") ?? false
    return json ? [{ method: request.method(), path, body: await response!.text() }] : []
  }
  page.on("requestfinished", (request) => {
    const path = new URL(request.url()).pathname
    if (path.startsWith("/api/")) kept.push(answer(request, path))
  })
  return async () => (await Promise.all(kept)).flat()
}

/** Checks `answers` held the ones the test is about, so a check of them examined something. */
function expectAnswered(answered: Answer[], method: string, path: string | RegExp, holding: string) {
  const at = (answer: Answer) => (typeof path === "string" ? answer.path === path : path.test(answer.path))
  expect(answered.some((answer) => answer.method === method && at(answer) && answer.body.includes(holding)), `${method} ${path} with ${holding}`).toBe(true)
}

/** Checks that none of `secrets` stayed in the page: its address, its storage, or its action log. */
async function expectForgotten(page: Page, secrets: readonly string[]) {
  const kept = [page.url(), await page.evaluate(() => JSON.stringify([{ ...localStorage }, { ...sessionStorage }])), JSON.stringify(await loggedSince(page, 0))]
  for (const secret of secrets) expect(kept.filter((text) => text.includes(secret)), secret).toEqual([])
}

async function choose(page: Page, card: ReturnType<Page["getByTestId"]>, action: string) {
  await card.getByTestId("mcp-menu").click()
  await page.getByRole("menuitem", { name: action, exact: true }).click()
}

/** An MCP origin that is its own authorization server, as the node's own tests serve one, minting `ACCESS_CANARY`. */
async function authServer(): Promise<{ server: Server; url: string }> {
  const server = createServer((request, response) => {
    request.resume()
    request.once("end", () => {
      const origin = `http://${request.headers.host}`
      const path = request.url ?? ""
      const answer = path.includes("oauth-protected-resource")
        ? { authorization_servers: [origin], resource: `${origin}${MCP_PATH}` }
        : path.includes("oauth-authorization-server")
          ? { issuer: origin, authorization_endpoint: `${origin}/authorize`, token_endpoint: `${origin}${TOKEN_PATH}`, code_challenge_methods_supported: ["S256"] }
          : path === TOKEN_PATH
            ? { access_token: ACCESS_CANARY, refresh_token: "e2e-refresh", expires_in: 3600 }
            : null
      response.writeHead(answer === null ? 404 : 200, { "content-type": "application/json", connection: "close" })
      response.end(answer === null ? "" : JSON.stringify(answer))
    })
  })
  server.listen(0, "127.0.0.1")
  await once(server, "listening")
  const address = server.address()
  if (!address || typeof address === "string") throw new Error("The fixture server did not bind a TCP port")
  return { server, url: `http://127.0.0.1:${address.port}${MCP_PATH}` }
}

test("the node tab adds a remote server, edits it without its header value, and removes it", async ({ page }) => {
  const file = await globalMcp()
  try {
    await signIn(page)
    const main = await openNodeMcp(page)
    const answered = answers(page)
    await expect(main.getByTestId("mcp-empty")).toBeVisible()

    await main.getByTestId("mcp-add").click()
    const form = main.getByTestId("mcp-form")
    await form.getByTestId("mcp-transport-stdio").click()
    await expect(form.getByTestId("mcp-stdio-note")).toHaveText(STDIO_RUNS_HERE)
    await form.getByTestId("mcp-transport-http").click()
    await form.getByTestId("mcp-name").fill("wiki")
    await form.getByTestId("mcp-url").fill("https://mcp.example.com/mcp")
    await form.getByTestId("mcp-headers-add").click()
    await form.getByTestId("mcp-headers-name").fill("X-Api-Key")
    await form.getByTestId("mcp-headers-value").fill(HEADER_CANARY)
    await form.getByTestId("mcp-form-save").click()
    await expectForgotten(page, [HEADER_CANARY])

    await expect(main.getByTestId("mcp-notice")).toContainText("Saved wiki.")
    const card = main.locator('[data-testid="mcp-server"][data-server="wiki"]')
    await expect(card.getByTestId("mcp-url-shown")).toHaveText("https://mcp.example.com/mcp")
    await expect(card).toContainText("Sends X-Api-Key")

    await card.getByTestId("mcp-switch").click()
    await expect(main.getByTestId("mcp-notice")).toContainText("Turned wiki off.")
    await expect(card.getByTestId("mcp-off")).toBeVisible()
    await expect(card.getByTestId("mcp-switch")).toHaveAttribute("aria-checked", "false")
    await card.getByTestId("mcp-switch").click()
    await expect(main.getByTestId("mcp-notice")).toContainText("Turned wiki on.")
    await expect(card.getByTestId("mcp-off")).toHaveCount(0)

    await choose(page, card, EDIT)
    await expect(form.getByTestId("mcp-url")).toHaveValue("https://mcp.example.com/mcp")
    await expect(form.getByTestId("mcp-headers-name")).toHaveValue("X-Api-Key")
    await expect(form.getByTestId("mcp-headers-value")).toHaveValue("")
    await form.getByTestId("mcp-timeout").fill("60")
    await form.getByTestId("mcp-form-save").click()
    await expect(card).toContainText(timeoutText(60_000))
    await expect(card).toContainText("Sends X-Api-Key")
    expect(await readFile(file, "utf8")).toContain(HEADER_CANARY)

    await choose(page, card, REMOVE)
    await page.getByTestId("mcp-remove-confirm").click()
    await expect(main.getByTestId("mcp-notice")).toContainText("Removed wiki.")
    await expect(main.getByTestId("mcp-empty")).toBeVisible()

    const shown = await answered()
    expectAnswered(shown, "PUT", serverPath(SELF_NODE, "wiki"), "revision")
    expectAnswered(shown, "GET", mcpPath(SELF_NODE), "X-Api-Key")
    expect(shown.filter((answer) => answer.body.includes(HEADER_CANARY))).toEqual([])
    await expectForgotten(page, [HEADER_CANARY])
  } finally {
    await rm(file, { force: true })
  }
})

test("a pasted redirect signs the node in to a server, and signing out forgets it", async ({ page }) => {
  const file = await globalMcp()
  const { server, url } = await authServer()
  try {
    await signIn(page)
    const main = await openNodeMcp(page)
    const answered = answers(page)
    await main.getByTestId("mcp-add").click()
    const form = main.getByTestId("mcp-form")
    await form.getByTestId("mcp-name").fill("issues")
    await form.getByTestId("mcp-url").fill(url)
    await form.getByTestId("mcp-oauth").click()
    await form.getByTestId("mcp-client-id").fill(CLIENT_ID)
    await form.getByTestId("mcp-form-save").click()
    const card = main.locator('[data-testid="mcp-server"][data-server="issues"]')

    await card.getByTestId("mcp-sign-in").click()
    const dialog = page.getByTestId("mcp-sign-in-dialog")
    const authorize = new URL((await dialog.getByTestId("mcp-sign-in-open").getAttribute("href"))!)
    expect(authorize.searchParams.get("client_id")).toBe(CLIENT_ID)
    const landed = new URL(authorize.searchParams.get("redirect_uri")!)
    landed.searchParams.set("code", CODE)
    landed.searchParams.set("state", authorize.searchParams.get("state")!)
    await dialog.getByTestId("mcp-sign-in-pasted").fill(landed.href)
    await dialog.getByTestId("mcp-sign-in-finish").click()
    await expectForgotten(page, [CODE, landed.href, ACCESS_CANARY])

    await expect(dialog).toBeHidden()
    await expectForgotten(page, [CODE, landed.href, ACCESS_CANARY])
    await expect(main.getByTestId("mcp-notice")).toContainText("Signed in to issues.")
    await expect(card.getByTestId("mcp-signed-in")).toHaveText(SIGNED_IN)
    await expect(card.getByTestId("mcp-sign-in")).toHaveCount(0)

    await choose(page, card, SIGN_OUT)
    await expect(main.getByTestId("mcp-notice")).toContainText("Signed out of issues.")
    await expect(card.getByTestId("mcp-signed-in")).toHaveCount(0)
    await expect(card.getByTestId("mcp-sign-in")).toBeVisible()

    await choose(page, card, REMOVE)
    await page.getByTestId("mcp-remove-confirm").click()
    await expect(main.getByTestId("mcp-empty")).toBeVisible()
    const shown = await answered()
    expectAnswered(shown, "POST", authPath(SELF_NODE, "issues"), "authorize_url")
    expectAnswered(shown, "POST", new RegExp(`^${authPath(SELF_NODE, "issues")}/[^/]+/finish$`), "signed_in")
    expect(shown.filter((answer) => [ACCESS_CANARY, CODE, landed.href].some((secret) => answer.body.includes(secret)))).toEqual([])
    await expectForgotten(page, [CODE, landed.href, ACCESS_CANARY])
  } finally {
    server.close()
    await rm(file, { force: true })
  }
})

const linkedNode = (id: string, label: string, online: boolean) => ({
  id, label, kind: "remote", online, managed: true, no_manage: false, incompatible: false, instances: [], sessions: { total: 0, offline: 0 }, scopes: [],
  created_at: null, last_seen: null, revoked_at: null,
})

/** Serves the hub's MCP page with one OAuth server and one it cannot lend, and answers each Manage nodes save as the
 * hub would, keeping what each save sent. */
async function serveHubMcp(page: Page, holders: Set<string>) {
  const posts: { ifMatch: string | undefined; body: unknown }[] = []
  let revision = REVISION
  const holding = (node: string, label: string, managed = true) => ({ node, label, managed, provider_accounts: [], endpoints: [], mcp: holders.has(node) ? [{ name: "wiki", keyless: false }] : [] })
  const listing = () => ({ revision: String(revision), nodes: [holding(GPU, "gpu"), holding(NAS, "nas"), holding(LAB, "lab", false)] })
  await page.route((url) => url.pathname === NODES, (route) => route.fulfill({ json: [linkedNode(GPU, "gpu", true), linkedNode(NAS, "nas", false), linkedNode(LAB, "lab", true)] }))
  await page.route((url) => url.pathname === HUB_MCP, (route) => route.fulfill({
    json: {
      servers: [
        { name: "wiki", transport: "http", url: "https://wiki.example.com/mcp", auth: "oauth", allow_private: false, lendable: true, sign_in: "signed_in", nodes: [...holders], shared_identity: holders.size > 1 },
        { name: "local", transport: "stdio", allow_private: false, lendable: false, unlendable: "stdio", nodes: [], shared_identity: false },
      ],
    },
  }))
  await page.route((url) => url.pathname === HUB_ASSIGNMENTS, (route) => {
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

test("the hub's MCP page assigns a server to two nodes, warns they share its sign-in, then takes it off one", async ({ page }) => {
  const holders = new Set<string>()
  const posts = await serveHubMcp(page, holders)
  await signIn(page)
  const main = await openServerPage(page, "nodes")
  await page.getByTestId("fleet-page-mcp").click()
  const wiki = main.locator('[data-testid="hub-mcp-server"][data-server="wiki"]')
  const local = main.locator('[data-testid="hub-mcp-server"][data-server="local"]')
  const resource = { kind: "mcp", name: "wiki", keyless: false }

  await expect(local.getByTestId("hub-mcp-unlendable")).toBeVisible()
  await expect(local.getByTestId("manage-nodes")).toHaveCount(0)
  await expect(wiki.getByTestId("hub-mcp-assigned")).toHaveText(usedBy(null, []))

  await wiki.getByTestId("manage-nodes").click()
  const dialog = page.getByTestId("manage-nodes-dialog")
  await expect(dialog.locator(`[data-node="${LAB}"]`).getByRole("checkbox")).toBeDisabled()
  await dialog.getByRole("checkbox", { name: "gpu" }).check()
  await dialog.getByRole("checkbox", { name: "nas" }).check()
  await dialog.getByTestId("manage-nodes-review").click()
  await expect(dialog.getByTestId("manage-nodes-warning")).toHaveText(SHARED_IDENTITY)
  await dialog.getByTestId("manage-nodes-save").click()
  await expect(dialog.getByTestId("manage-nodes-summary")).toHaveText("2 assigned")
  await dialog.getByTestId("manage-nodes-done").click()
  await expect(wiki.getByTestId("hub-mcp-assigned")).toHaveText(usedBy(false, ["gpu", "nas"]))
  await expect(wiki.getByTestId("hub-mcp-shared")).toHaveText(SHARED_IDENTITY)
  await expect(wiki.getByTestId("manage-nodes")).toBeFocused()

  await wiki.getByTestId("manage-nodes").click()
  await dialog.getByRole("checkbox", { name: "nas" }).uncheck()
  await dialog.getByTestId("manage-nodes-review").click()
  await expect(dialog.getByTestId("manage-nodes-warning")).toHaveCount(0)
  await dialog.getByTestId("manage-nodes-save").click()
  await expect(dialog.getByTestId("manage-nodes-summary")).toHaveText("1 removed")
  await dialog.getByTestId("manage-nodes-done").click()
  await expect(wiki.getByTestId("hub-mcp-assigned")).toHaveText(usedBy(false, ["gpu"]))
  await expect(wiki.getByTestId("hub-mcp-shared")).toHaveCount(0)

  expect(posts).toEqual([
    { ifMatch: `"${REVISION}"`, body: { changes: [{ resource, add: [{ node: GPU }, { node: NAS }], remove: [] }] } },
    { ifMatch: `"${REVISION + 1}"`, body: { changes: [{ resource, add: [], remove: [{ node: NAS }] }] } },
  ])
})

test("the hub's MCP page adds its own server, turns it off and on, edits it, and removes it", async ({ page }) => {
  const file = await globalMcp()
  try {
    await signIn(page)
    const main = await openServerPage(page, "nodes")
    await page.getByTestId("fleet-page-mcp").click()
    await expect(main.getByTestId("hub-mcp-empty")).toBeVisible()

    await main.getByTestId("mcp-add").click()
    const form = main.getByTestId("mcp-form")
    await form.getByTestId("mcp-name").fill("wiki")
    await form.getByTestId("mcp-url").fill("https://mcp.example.com/mcp")
    await form.getByTestId("mcp-form-save").click()
    await expect(main.getByTestId("mcp-notice")).toContainText("Saved wiki.")
    const card = main.locator('[data-testid="hub-mcp-server"][data-server="wiki"]')
    await expect(card.getByTestId("mcp-url-shown")).toHaveText("https://mcp.example.com/mcp")
    await expect(card.getByTestId("hub-mcp-assigned")).toHaveText(usedBy(true, []))
    await expect(card.getByTestId("manage-nodes")).toBeVisible()

    await card.getByTestId("mcp-switch").click()
    await expect(main.getByTestId("mcp-notice")).toContainText("Turned wiki off.")
    await expect(card.getByTestId("mcp-off")).toBeVisible()
    expect(await readFile(file, "utf8")).toContain("enabled = false")
    await card.getByTestId("mcp-switch").click()
    await expect(main.getByTestId("mcp-notice")).toContainText("Turned wiki on.")
    await expect(card.getByTestId("mcp-off")).toHaveCount(0)

    await choose(page, card, EDIT)
    await form.getByTestId("mcp-timeout").fill("60")
    await form.getByTestId("mcp-form-save").click()
    await expect(card).toContainText(timeoutText(60_000))

    await choose(page, card, REMOVE)
    await expect(page.getByRole("alertdialog")).toContainText(HUB_REMOVE_DETAIL)
    await page.getByTestId("mcp-remove-confirm").click()
    await expect(main.getByTestId("mcp-notice")).toContainText("Removed wiki.")
    await expect(main.getByTestId("hub-mcp-empty")).toBeVisible()
  } finally {
    await rm(file, { force: true })
  }
})

/** Adds a server on the hub's MCP page through its form: a remote one at `url`, or a command `program`. */
async function addHubServer(page: Page, name: string, target: { url: string } | { program: string }) {
  const main = page.getByRole("main")
  await main.getByTestId("mcp-add").first().click()
  const form = main.getByTestId("mcp-form")
  if ("program" in target) await form.getByTestId("mcp-transport-stdio").click()
  await form.getByTestId("mcp-name").fill(name)
  if ("url" in target) await form.getByTestId("mcp-url").fill(target.url)
  else await form.getByTestId("mcp-program").fill(target.program)
  await form.getByTestId("mcp-form-save").click()
  await expect(main.getByTestId("mcp-notice")).toContainText(`Saved ${name}.`)
  await expect(main.locator(`[data-testid="hub-mcp-server"][data-server="${name}"]`).getByTestId("mcp-switch")).toBeVisible()
}

test("a server turned off for this hub goes to a node through Manage nodes, and a command server offers only this hub", async ({ page }, info) => {
  const file = await globalMcp()
  const holders = new Set<string>()
  const posts: unknown[] = []
  await page.route((url) => url.pathname === NODES, (route) => route.fulfill({ json: [linkedNode(GPU, "gpu", true), linkedNode(NAS, "nas", false)] }))
  await page.route((url) => url.pathname === HUB_MCP, async (route) => {
    const answered = await route.fetch()
    const read = await answered.json() as { servers: { name: string; nodes: string[] }[] }
    await route.fulfill({ json: { servers: read.servers.map((server) => (server.name === "wiki" ? { ...server, nodes: [...holders] } : server)) } })
  })
  await page.route((url) => url.pathname === HUB_ASSIGNMENTS, (route) => {
    const request = route.request()
    const holding = (node: string, label: string) => ({ node, label, managed: true, provider_accounts: [], endpoints: [], mcp: holders.has(node) ? [{ name: "wiki", keyless: true }] : [] })
    const listing = () => ({ revision: String(REVISION + posts.length), nodes: [holding(GPU, "gpu"), holding(NAS, "nas")] })
    if (request.method() !== "POST") return route.fulfill({ json: listing() })
    const body = request.postDataJSON() as { changes: { resource: unknown; add: { node: string }[] }[] }
    posts.push(body)
    const results = body.changes.flatMap(({ resource, add }) => add.map(({ node }) => (holders.add(node), { resource, node, outcome: "assigned" })))
    return route.fulfill({ json: { ...listing(), results } })
  })
  try {
    await signIn(page)
    const main = await openServerPage(page, "nodes")
    await page.getByTestId("fleet-page-mcp").click()
    await addHubServer(page, "wiki", { url: "https://mcp.example.com/mcp" })
    await addHubServer(page, "local", { program: "local-mcp" })
    const wiki = main.locator('[data-testid="hub-mcp-server"][data-server="wiki"]')
    const local = main.locator('[data-testid="hub-mcp-server"][data-server="local"]')

    await wiki.getByTestId("manage-nodes").click()
    const dialog = page.getByTestId("manage-nodes-dialog")
    const hubRow = dialog.getByTestId("manage-nodes-hub")
    await expect(hubRow.getByRole("checkbox")).toBeChecked()
    await hubRow.getByRole("checkbox").uncheck()
    await dialog.getByRole("checkbox", { name: "gpu" }).check()
    await dialog.getByTestId("manage-nodes-review").click()
    await expect(dialog.getByTestId("manage-nodes-hub-change")).toHaveText(HUB_MCP_WORDS.review.off)
    await dialog.getByTestId("manage-nodes-save").click()
    await expect(dialog.getByTestId("manage-nodes-hub-result")).toHaveAttribute("data-outcome", "off")
    await expect(dialog.getByTestId("manage-nodes-summary")).toHaveText(`1 ${HUB_MCP_WORDS.result.off.toLowerCase()}, 1 assigned`)
    await dialog.getByTestId("manage-nodes-done").click()

    expect(posts).toEqual([{ changes: [{ resource: { kind: "mcp", name: "wiki", keyless: true }, add: [{ node: GPU }], remove: [] }] }])
    expect(await readFile(file, "utf8")).toContain("enabled = false")
    await expect(wiki.getByTestId("mcp-off")).toHaveText(NODES_ONLY)
    await expect(wiki.getByTestId("mcp-switch")).toHaveAttribute("aria-checked", "false")
    await expect(wiki.getByTestId("hub-mcp-assigned")).toHaveText(usedBy(false, ["gpu"]))

    await local.getByTestId("manage-nodes").click()
    await expect(dialog.getByTestId("manage-nodes-hub").getByRole("checkbox")).toBeEnabled()
    await expect(dialog.getByTestId("manage-nodes-row")).toHaveCount(0)
    await expect(dialog.getByTestId("manage-nodes-none")).toContainText(unlendableText("stdio", undefined))
    await page.keyboard.press("Escape")
    await wiki.getByTestId("manage-nodes").click()
    await expect(dialog.getByTestId("manage-nodes-hub")).toBeVisible()
    await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-manage-nodes-hub-row.png`), animations: "disabled" })
  } finally {
    await rm(file, { force: true })
  }
})
