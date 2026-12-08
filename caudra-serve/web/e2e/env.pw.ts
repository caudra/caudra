import { expect, test, type Locator, type Page } from "@playwright/test"
import { execFile, spawn, type ChildProcess } from "node:child_process"
import { once } from "node:events"
import { appendFile, mkdir, readFile, realpath, rm, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { SAVE } from "../client/src/chat/ask-words"
import { STATUS_LABELS } from "../client/src/env/text"
import { ASK_SECRET, WEB_SECRET_PROMPT, WEB_SECRET_REPLY } from "./model"
import { openServerPage } from "./settings"

const exec = promisify(execFile)
const LINK_COMMAND = /^caudra link '([^']+)'$/
const LINKED = /^Linked to hub /m
const NODE_CONFIG = `version = 7\n[experimental]\nserve = true\n[provider]\ndefault_model = "scripted/scripted"\nallowed_models = ["scripted/*"]\n[models]\nrefresh = false\n[telemetry]\nenabled = false\n[link]\nauto_local = false\n`
const NODE_LOG = "node.log"
const LINK_TIMEOUT = 30_000
const LEASE_TIMEOUT = 30_000
const REPLY_TIMEOUT = 60_000
const STOP_TIMEOUT = 5_000
const SECRET_CANARY = "e2e-lent-secret-canary-7731"
const NODE_SECRET_CANARY = "e2e-node-secret-canary-2290"
const SESSION_SECRET_CANARY = "e2e-session-secret-canary-5518"
const KEPT_CANARY = "e2e-kept-on-hub-canary-6083"
const HOST_NAME = "E2E_HOST_ONLY"
const HOST_CANARY = "e2e-host-value-canary-4402"
const SESSION_SECRET = "SESSION_ONLY"
const TYPEID_ALPHABET = "0123456789abcdefghjkmnpqrstvwxyz"
const HOUR_MS = 3_600_000

interface Runtime { binary: string; env: NodeJS.ProcessEnv; project: string }
interface NodeMachine { dir: string; root: string; env: NodeJS.ProcessEnv }

async function runtime(): Promise<Runtime> {
  return JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
}

async function nodeMachine(hub: Runtime, name: string): Promise<NodeMachine> {
  const dir = join(process.env.E2E_ARTIFACTS!, `env-node-${name}`)
  await rm(dir, { recursive: true, force: true })
  const env: NodeJS.ProcessEnv = {
    ...hub.env,
    HOME: join(dir, "home"),
    TMPDIR: dir,
    XDG_CONFIG_HOME: join(dir, "c"),
    XDG_STATE_HOME: join(dir, "s"),
    XDG_DATA_HOME: join(dir, "d"),
    XDG_CACHE_HOME: join(dir, "k"),
    [HOST_NAME]: HOST_CANARY,
  }
  const config = join(env.XDG_CONFIG_HOME!, env.CAUDRA_NAMESPACE!)
  const root = join(dir, "root")
  for (const path of [env.HOME!, env.XDG_STATE_HOME!, env.XDG_DATA_HOME!, env.XDG_CACHE_HOME!, config, root]) await mkdir(path, { recursive: true, mode: 0o700 })
  await writeFile(join(config, "providers.toml"), await readFile(join(hub.env.XDG_CONFIG_HOME!, hub.env.CAUDRA_NAMESPACE!, "providers.toml")))
  await writeFile(join(config, "caudra.toml"), NODE_CONFIG)
  return { dir, root: await realpath(root), env }
}

function printed(process: ChildProcess, line: RegExp): Promise<void> {
  return new Promise((resolve, reject) => {
    let output = ""
    const timeout = setTimeout(() => reject(new Error(`caudra node printed no ${line} within ${LINK_TIMEOUT} ms: ${output}`)), LINK_TIMEOUT)
    process.stdout!.on("data", (chunk) => {
      output += chunk.toString()
      if (line.test(output)) { clearTimeout(timeout); resolve() }
    })
    process.once("exit", (code) => { clearTimeout(timeout); reject(new Error(`caudra node exited (${code}): ${output}`)) })
  })
}

async function stop(process: ChildProcess | undefined) {
  if (!process?.pid || process.exitCode !== null || process.signalCode !== null) return
  const exited = once(process, "exit")
  process.kill("SIGTERM")
  const force = setTimeout(() => process.kill("SIGKILL"), STOP_TIMEOUT)
  await exited
  clearTimeout(force)
}

async function invitation(page: Page): Promise<string> {
  await page.getByTestId("fleet").getByTestId("pair-node").click()
  const pair = page.getByRole("dialog", { name: "Pair a node", exact: true })
  const command = await pair.getByTestId("link-command").locator("code").first().textContent()
  const url = command?.match(LINK_COMMAND)?.[1]
  expect(url, `the Pair dialog shows a caudra link command, not ${command}`).toBeDefined()
  await page.keyboard.press("Escape")
  await expect(pair).not.toBeVisible()
  return url!
}

/** Pairs `machine` as `label`, starts `caudra node` there, and answers its id once the hub lists it online. */
async function linkNode(page: Page, hub: Runtime, machine: NodeMachine, label: string): Promise<{ node: ChildProcess; id: string }> {
  await exec(hub.binary, ["link", await invitation(page), "--pair-only"], { env: machine.env, cwd: machine.root })
  const node = spawn(hub.binary, ["node", "--root", machine.root, "--name", label], { env: machine.env, cwd: machine.root, stdio: ["ignore", "pipe", "pipe"] })
  node.stderr!.on("data", (chunk) => { void appendFile(join(machine.dir, NODE_LOG), chunk) })
  await printed(node, LINKED)
  const card = page.getByTestId("fleet").getByTestId("node-card").filter({ has: page.getByTestId("node-label").getByText(label, { exact: true }) })
  await expect(card).toContainText("Online", { timeout: LINK_TIMEOUT })
  return { node, id: (await card.getAttribute("data-node-id"))! }
}

async function signIn(page: Page, hub: Runtime) {
  const { stdout } = await exec(hub.binary, ["serve"], { env: hub.env, cwd: hub.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
}

/** Keeps every `/api` answer body from now on, to check no secret came back. */
function answers(page: Page): () => Promise<string[]> {
  const kept: Promise<string>[] = []
  page.on("response", (response) => {
    const json = response.headers()["content-type"]?.startsWith("application/json") ?? false
    if (json && new URL(response.url()).pathname.startsWith("/api/")) kept.push(response.text().catch(() => ""))
  })
  return () => Promise.all(kept)
}

/** A new UUIDv7 session id as the hub names one, for a session secret written beside it. */
function sessionId(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(16))
  const now = BigInt(Date.now())
  for (let index = 0; index < 6; index++) bytes[index] = Number((now >> BigInt(8 * (5 - index))) & 0xffn)
  bytes[6] = (bytes[6]! & 0x0f) | 0x70
  bytes[8] = (bytes[8]! & 0x3f) | 0x80
  const bits = bytes.reduce((value, byte) => (value << 8n) | BigInt(byte), 0n)
  const digits = Array.from({ length: 26 }, (_, index) => TYPEID_ALPHABET[Number((bits >> BigInt(5 * (25 - index))) & 31n)])
  return `ses_${digits.join("")}`
}

async function addEntry(page: Page, label: string, name: string, value: string, secret = false) {
  const main = page.getByRole("main")
  await main.getByTestId("hub-env-add").click()
  const form = page.getByTestId("hub-env-form")
  await form.getByTestId("hub-env-label").fill(label)
  await form.getByTestId("hub-env-name").fill(name)
  if (secret) {
    await form.getByTestId("hub-env-kind").click()
    await page.getByRole("option", { name: "Secret", exact: true }).click()
  }
  await form.getByTestId("hub-env-value").fill(value)
  await form.getByTestId("hub-env-save").click()
  await expect(form).toHaveCount(0)
}

function entry(page: Page, name: string, label: string): Locator {
  return page.locator(`[data-testid="hub-env-group"][data-name="${name}"]`).getByTestId("hub-env-entry").filter({ has: page.getByTestId("hub-env-entry-label").getByText(label, { exact: true }) })
}

async function lend(page: Page, name: string, label: string, nodeLabel: string, expectedDetail?: string) {
  await entry(page, name, label).getByTestId("manage-nodes").click()
  const dialog = page.getByTestId("manage-nodes-dialog")
  const box = dialog.getByRole("checkbox", { name: nodeLabel, exact: true })
  if (expectedDetail) await expect(dialog.getByTestId("manage-nodes-row").filter({ hasText: nodeLabel })).toContainText(expectedDetail)
  await box.check()
  await dialog.getByTestId("manage-nodes-review").click()
  await dialog.getByTestId("manage-nodes-save").click()
  await expect(dialog.getByTestId("manage-nodes-result")).toHaveAttribute("data-outcome", "assigned")
  await dialog.getByTestId("manage-nodes-done").click()
}

function lentRow(page: Page, name: string): Locator {
  return page.locator(`[data-testid="env-lent-row"][data-name="${name}"]`)
}

async function openNodeEnv(page: Page, id: string) {
  await page.goto(`/nodes/${id}/env`)
  await expect(page.getByTestId("env-sections")).toBeVisible()
}

/** Reads the node's tab again until its lent `name` is `label` in `state`, as the node leases it in the background. */
async function expectLent(page: Page, id: string, name: string, label: string, state: string) {
  await expect(async () => {
    await openNodeEnv(page, id)
    await expect(lentRow(page, name)).toContainText(label, { timeout: 1_000 })
    await expect(lentRow(page, name)).toHaveAttribute("data-state", state, { timeout: 1_000 })
  }).toPass({ timeout: LEASE_TIMEOUT })
}

test("the hub lends two entries of one name to two nodes, switches one, and a node's own value wins", async ({ page }, info) => {
  test.setTimeout(360_000)
  const hub = await runtime()
  const prodBox = `prod box ${info.project.name}`
  const stagingBox = `staging box ${info.project.name}`
  const NAME = `AWS_PROFILE_${info.project.name.toUpperCase().replace(/[^A-Z0-9]/g, "_")}`
  const SECRET_NAME = `DEPLOY_TOKEN_${info.project.name.toUpperCase().replace(/[^A-Z0-9]/g, "_")}`
  const machines = [await nodeMachine(hub, `${info.project.name}-prod`), await nodeMachine(hub, `${info.project.name}-staging`)]
  const hubState = join(hub.env.XDG_STATE_HOME!, hub.env.CAUDRA_NAMESPACE!)
  const session = sessionId()
  const sessionSecretDir = join(hubState, "sessions", session, "secrets")
  const nodes: ChildProcess[] = []
  const answered = answers(page)
  try {
    await signIn(page, hub)
    await openServerPage(page, "nodes")
    const prod = await linkNode(page, hub, machines[0]!, prodBox)
    nodes.push(prod.node)
    const staging = await linkNode(page, hub, machines[1]!, stagingBox)
    nodes.push(staging.node)

    await test.step("add prod and staging entries of one name, and a secret entry", async () => {
      await page.goto("/hub/env")
      await addEntry(page, "prod", NAME, "prod-readonly")
      await addEntry(page, "staging", NAME, "staging")
      await addEntry(page, "deploy", SECRET_NAME, SECRET_CANARY, true)
      const group = page.locator(`[data-testid="hub-env-group"][data-name="${NAME}"]`)
      await expect(group.getByTestId("hub-env-entry")).toHaveCount(2)
      await expect(entry(page, NAME, "prod").getByTestId("hub-env-used")).toBeVisible()
      await expect(entry(page, NAME, "staging").getByTestId("hub-env-used")).toHaveCount(0)
      await expect(entry(page, SECRET_NAME, "deploy").getByTestId("hub-env-value-shown-reveal")).toHaveCount(0)
      await entry(page, NAME, "prod").getByTestId("hub-env-value-shown-reveal").click()
      await expect(entry(page, NAME, "prod").getByTestId("hub-env-value-shown")).toHaveText("prod-readonly")
    })

    await test.step("lend prod and the secret to one node, staging to the other", async () => {
      await lend(page, NAME, "prod", prodBox)
      await lend(page, SECRET_NAME, "deploy", prodBox)
      await lend(page, NAME, "staging", stagingBox)
      await expectLent(page, prod.id, NAME, "prod", "active")
      await expectLent(page, prod.id, SECRET_NAME, "deploy", "active")
      await expectLent(page, staging.id, NAME, "staging", "active")
      await expect(lentRow(page, NAME).getByTestId("env-lent-status")).toHaveText(STATUS_LABELS.active)
    })

    await test.step("switch the prod node to staging", async () => {
      await page.goto("/hub/env")
      await lend(page, NAME, "staging", prodBox, "Uses prod")
      await expectLent(page, prod.id, NAME, "staging", "active")
    })

    await test.step("a node's own variable overrides the lent one", async () => {
      await openNodeEnv(page, staging.id)
      await page.getByTestId("env-variable-add").click()
      const form = page.getByTestId("env-variable-form")
      await form.getByTestId("env-variable-name").fill(NAME)
      await form.getByTestId("env-variable-value").fill("local")
      await form.getByTestId("env-variable-save").click()
      await expect(page.locator(`[data-testid="env-variable"][data-name="${NAME}"]`)).toBeVisible()
      await expectLent(page, staging.id, NAME, "staging", "overridden")
    })

    await test.step("a secret card on the node's session keeps the value on the hub, lent to that node", async () => {
      await page.goto("/")
      const flow = page.getByTestId("new-session-flow").filter({ visible: true })
      const chip = flow.getByTestId("place-chip")
      await expect(chip).toBeVisible()
      if ((await chip.getAttribute("aria-expanded")) !== "true") await chip.click()
      await flow.getByRole("combobox", { name: "Machine", exact: true }).selectOption(prod.id)
      const project = flow.getByRole("combobox", { name: "Project", exact: true })
      await expect(project.getByRole("option", { name: machines[0]!.root, exact: true })).toBeAttached()
      await project.selectOption({ label: machines[0]!.root })
      await flow.getByTestId("use-place").click()
      await flow.getByTestId("new-session").click()
      await page.getByTestId("prompt").fill(WEB_SECRET_PROMPT)
      await page.getByTestId("send").click()
      const card = page.getByTestId("attention-seat").locator("[data-shown=true]").getByTestId("secret-card")
      await expect(card).toBeVisible({ timeout: REPLY_TIMEOUT })
      await card.getByLabel(ASK_SECRET.label).fill(KEPT_CANARY)
      await card.getByTestId("secret-hub").check()
      await expect(card.getByTestId("secret-hub-label")).toHaveValue(prodBox)
      await card.getByRole("button", { name: SAVE, exact: true }).click()
      await expect(page.getByText(WEB_SECRET_REPLY, { exact: true })).toBeVisible({ timeout: REPLY_TIMEOUT })
      await expectLent(page, prod.id, ASK_SECRET.name, prodBox, "active")
    })

    await test.step("a node's own secret, and host names without values", async () => {
      await openNodeEnv(page, prod.id)
      await page.getByTestId("env-secret-add").click()
      const form = page.getByTestId("env-secret-form")
      await form.getByTestId("env-secret-name").fill("NODE_TOKEN")
      await form.getByTestId("env-secret-value").fill(NODE_SECRET_CANARY)
      await form.getByTestId("env-secret-save").click()
      await expect(page.locator('[data-testid="env-secret"][data-name="NODE_TOKEN"]')).toBeVisible()
      await page.getByTestId("env-host-filter").fill(HOST_NAME)
      await expect(page.locator(`[data-testid="env-host"][data-name="${HOST_NAME}"]`)).toBeVisible()
      await expect(page.getByTestId("env-forwarded")).not.toContainText(HOST_CANARY)
    })

    await test.step("a session secret renews and is deleted", async () => {
      await mkdir(sessionSecretDir, { recursive: true, mode: 0o700 })
      await writeFile(join(sessionSecretDir, SESSION_SECRET), JSON.stringify({ value: SESSION_SECRET_CANARY, saved_at: Date.now() - 20 * HOUR_MS }), { mode: 0o600 })
      await page.goto("/nodes/self/env")
      const row = page.locator(`[data-testid="env-secret"][data-name="${SESSION_SECRET}"]`)
      await expect(row.getByTestId("env-secret-expiry")).toContainText(/Expires in [34] h/)
      await row.getByTestId("env-secret-menu").click()
      await page.getByRole("menuitem", { name: "Renew 24 h" }).click()
      await expect(row.getByTestId("env-secret-expiry")).toContainText(/Expires in 2[0-9] h/)
      await expect(async () => {
        await row.getByTestId("env-secret-menu").click()
        await page.getByRole("menuitem", { name: "Delete" }).click({ timeout: 2_000 })
      }).toPass({ timeout: 15_000 })
      await page.getByTestId("env-secret-delete-confirm").click()
      await expect(row).toHaveCount(0)
    })

    const bodies = await answered()
    expect(bodies.length).toBeGreaterThan(0)
    for (const canary of [SECRET_CANARY, NODE_SECRET_CANARY, SESSION_SECRET_CANARY, HOST_CANARY, KEPT_CANARY]) {
      expect(bodies.filter((body) => body.includes(canary)), canary).toEqual([])
    }
  } finally {
    for (const node of nodes) await stop(node)
    await rm(join(hubState, "sessions", session), { recursive: true, force: true })
  }
})
