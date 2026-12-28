import { expect, test, type Locator, type Page, type Route } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

import { CHANGED_ON_NODE, DIFFERENT_KEPT, OFFLINE_NOT_ATTEMPTED } from "../client/src/bulk/apply"
import { OUTCOME_LABELS } from "../client/src/bulk/outcomes"
import { STRATEGY_LABELS } from "../client/src/provider-accounts/pool"
import { applyKeyLabel, chosenCount, SHOW_NODES } from "../client/src/bulk/words"
import { selectNode } from "../client/src/nodes/fleet"
import { testNodeId } from "../client/src/test/ids"
import { stepBackUnderHeaders } from "./sticky"

const exec = promisify(execFile)
const NODES = "/api/nodes"
const SELF_SETTINGS = "/api/n/self/manage/settings"
const SELF_PROVIDER_ACCOUNTS = "/api/n/self/manage/provider-accounts"
const THEME = "ui.theme"
const LIGHT = "light"
const INPUT_LINES = "ui.max_input_lines"
const LINES = 12
const STALE = 412
const OPERATIONS = ["settings.read", "settings.write", "provider_accounts.read", "provider_accounts.write"]
const STALE_READ_CHECK = "agent.stale_read_check"

/** A paired node behind the hub, holding a theme and a strategy, refusing its first `stale` writes as changed, and
 * never answering a write while `hold` is set. */
type Strategy = "drain" | "ordered" | "paced"

interface FakeNode {
  hold?: boolean
  id: string
  label: string
  online: boolean
  theme: string | null
  strategy: Strategy
  openai?: Strategy
  revision: number
  stale: number
}

const GPU: FakeNode = { id: testNodeId("gpu"), label: "gpu", online: true, theme: null, strategy: "drain", revision: 1, stale: 0 }
const LAB: FakeNode = { id: testNodeId("lab"), label: "lab", online: true, theme: "solarized", strategy: "paced", revision: 1, stale: 0 }
const NAS: FakeNode = { id: testNodeId("nas"), label: "nas", online: false, theme: null, strategy: "drain", revision: 1, stale: 0 }

function paired(node: FakeNode) {
  return {
    id: node.id, label: node.label, kind: "remote", online: node.online, managed: true, no_manage: false, instances: [], sessions: { total: 0, offline: 0 },
    scopes: [], created_at: null, last_seen: null, revoked_at: null,
  }
}

const envelope = (value: string | number) => ({
  stored: { state: "value", value }, effective: { state: "value", value },
  source: "global", locked_by: null, revision: "1", applies: "now", env_invalid: false,
})

const provider = (slug: string, name: string, strategy: Strategy) => ({
  provider: slug, name, auto: true, overridden: false, locked_by: null, strategy, switch_below: 5, prefer_below: 20,
  windows: null, next: null, selection: "auto", effective_selection: "auto", accounts: [],
})

function providerAccounts(node: FakeNode) {
  return {
    revision: String(node.revision),
    across: [],
    providers: [provider("anthropic", "Anthropic", node.strategy), provider("openai", "OpenAI", node.openai ?? "drain")],
  }
}

async function signIn(page: Page) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
}

/** Pairs `nodes` with the hub, which stores a light theme, 12 input lines, the ordered Anthropic strategy and the paced
 * OpenAI one, and answers every write. Each node knows every key the hub does. */
async function fleet(page: Page, nodes: FakeNode[]) {
  const writes: { node: string; ifMatch: string | undefined; body: unknown }[] = []
  let defaults: Record<string, unknown> = {}
  await page.route((url) => url.pathname === NODES, (route) => route.fulfill({ json: nodes.map(paired) }))
  await page.route((url) => url.pathname === SELF_SETTINGS, async (route) => {
    if (route.request().method() !== "GET") return route.fallback()
    const real = await (await route.fetch()).json()
    defaults = real.settings
    return route.fulfill({ json: { ...real, settings: { ...real.settings, [THEME]: envelope(LIGHT), [INPUT_LINES]: envelope(LINES) } } })
  })
  await page.route((url) => url.pathname === SELF_PROVIDER_ACCOUNTS, (route) => route.fulfill({ json: providerAccounts({ ...GPU, strategy: "ordered", openai: "paced" }) }))
  for (const node of nodes) {
    await page.route((url) => url.pathname.startsWith(`/api/n/${node.id}/manage/`), async (route: Route) => {
      const request = route.request()
      const path = new URL(request.url()).pathname
      if (!node.online) return route.fulfill({ status: 503, body: "This node is paired but not linked now" })
      if (path.endsWith("/capabilities")) return route.fulfill({ json: { version: 1, operations: OPERATIONS } })
      if (request.method() === "GET" && path.endsWith("/settings")) {
        const settings = node.theme === null ? defaults : { ...defaults, [THEME]: envelope(node.theme) }
        return route.fulfill({ json: { revision: String(node.revision), project: null, settings } })
      }
      if (request.method() === "GET") return route.fulfill({ json: providerAccounts(node) })
      const body = request.postDataJSON()
      writes.push({ node: node.label, ifMatch: request.headers()["if-match"], body })
      if (node.hold) return
      if (node.stale > 0 || request.headers()["if-match"] !== `"${node.revision}"`) {
        node.stale -= 1
        node.revision += 1
        return route.fulfill({ status: STALE, json: { error: "changed", kind: "stale_revision" } })
      }
      node.revision += 1
      if (path.endsWith("/settings")) {
        const edits: { key: string; value?: string }[] = body.edits
        node.theme = edits.find((edit) => edit.key === THEME)?.value ?? node.theme
        return route.fulfill({ json: { revision: String(node.revision), changed: edits.map((edit) => ({ key: edit.key, applies: edit.key === THEME ? "now" : "new_session" })) } })
      }
      if (path.endsWith("/openai")) node.openai = body.strategy
      else node.strategy = body.strategy
      return route.fulfill({ json: { revision: String(node.revision), applies: "now" } })
    })
  }
  return writes
}

const result = (page: Page, node: FakeNode) => page.getByTestId("bulk-apply-result").and(page.locator(`[data-node="${node.id}"]`))
const choice = (dialog: Locator, key: string) => dialog.getByTestId("bulk-apply-choice").and(dialog.locator(`[data-key="${key}"]`))
const groupOf = (dialog: Locator, key: string) => dialog.getByTestId("bulk-apply-group").filter({ has: dialog.page().locator(`[data-testid="bulk-apply-choice"][data-key="${key}"]`) })

test("nodes chosen on Nodes take a setting copied from the hub, a node with its own value and an offline node are left alone, and a changed node is shown before a new review", async ({ page }) => {
  const writes = await fleet(page, [{ ...GPU, stale: 1 }, { ...LAB }, { ...NAS }])
  await signIn(page)
  await page.goto("/nodes")
  const main = page.getByRole("main")
  for (const node of [GPU, LAB, NAS]) await main.getByRole("checkbox", { name: selectNode(node.label), exact: true }).click()
  await expect(page.getByTestId("nodes-selection-bar")).toContainText("3 selected")

  await page.getByTestId("nodes-apply-setting").click()
  const dialog = page.getByTestId("bulk-apply-dialog")
  await dialog.getByTestId("bulk-apply-setting-search").fill(THEME)
  await choice(dialog, THEME).getByRole("checkbox").click()
  await dialog.getByTestId("bulk-apply-next").click()
  await expect(dialog.getByRole("checkbox", { name: GPU.label, exact: true })).toBeChecked()
  await dialog.getByTestId("bulk-apply-review").click()

  await expect(dialog.getByTestId("bulk-apply-changes")).toContainText(GPU.label)
  await expect(dialog.getByTestId("bulk-apply-different")).toContainText(LAB.label)
  await expect(dialog.getByTestId("bulk-apply-not-attempted")).toContainText(OFFLINE_NOT_ATTEMPTED)
  await dialog.getByTestId("bulk-apply-apply").click()

  await expect(result(page, GPU)).toHaveAttribute("data-outcome", "changed")
  await expect(result(page, GPU)).toContainText(CHANGED_ON_NODE)
  await expect(result(page, LAB)).toContainText(DIFFERENT_KEPT)
  await expect(result(page, NAS)).toHaveAttribute("data-outcome", "not_attempted")
  await dialog.getByTestId("bulk-apply-review-changed").click()
  await dialog.getByTestId("bulk-apply-apply").click()
  await expect(result(page, GPU)).toHaveAttribute("data-outcome", "saved")
  await dialog.getByTestId("bulk-apply-done").click()

  await expect(page.getByTestId("nodes-apply-setting")).toBeFocused()
  await expect(page.getByTestId("bulk-apply-receipt")).toContainText(`${THEME}: 1 saved`)
  expect(writes).toEqual([
    { node: GPU.label, ifMatch: '"1"', body: { edits: [{ op: "set", key: THEME, value: LIGHT }] } },
    { node: GPU.label, ifMatch: '"2"', body: { edits: [{ op: "set", key: THEME, value: LIGHT }] } },
  ])
})

test("a key on a node's Settings page goes to the nodes chosen, replacing a different value only when asked", async ({ page }) => {
  const writes = await fleet(page, [{ ...GPU }, { ...LAB }])
  await signIn(page)
  await page.goto("/nodes/self/settings/ui")
  await page.getByRole("main").getByRole("button", { name: applyKeyLabel("Theme"), exact: true }).click()
  const dialog = page.getByTestId("bulk-apply-dialog")
  await dialog.getByTestId("bulk-apply-all").click()
  await dialog.getByTestId("bulk-apply-review").click()
  await dialog.getByTestId("bulk-apply-replace").click()
  await dialog.getByTestId("bulk-apply-apply").click()

  await expect(dialog.getByTestId("bulk-apply-summary")).toHaveText("2 saved")
  expect(writes.map((write) => write.node).sort()).toEqual([GPU.label, LAB.label])
})

test("a provider's strategy goes to other nodes without their pins or order", async ({ page }) => {
  const writes = await fleet(page, [{ ...GPU }])
  await signIn(page)
  await page.goto("/nodes/self/providers")
  await page.getByRole("region", { name: "Anthropic" }).getByTestId("strategy-apply-others").click()
  const dialog = page.getByTestId("bulk-apply-dialog")
  await dialog.getByRole("checkbox", { name: GPU.label, exact: true }).click()
  await dialog.getByTestId("bulk-apply-review").click()
  await expect(dialog.getByTestId("bulk-apply-changes")).toContainText(STRATEGY_LABELS.ordered)
  await dialog.getByTestId("bulk-apply-apply").click()

  await expect(result(page, GPU)).toHaveAttribute("data-outcome", "saved")
  expect(writes).toEqual([{ node: GPU.label, ifMatch: '"1"', body: { strategy: "ordered" } }])
})

test("a reload mid-run keeps every node's outcome, and a write sent without an answer is unknown", async ({ page }) => {
  const writes = await fleet(page, [{ ...GPU, hold: true }, { ...LAB }, { ...NAS }])
  await signIn(page)
  await page.goto("/nodes/self/settings/ui")
  await page.getByRole("main").getByRole("button", { name: applyKeyLabel("Theme"), exact: true }).click()
  const dialog = page.getByTestId("bulk-apply-dialog")
  await dialog.getByTestId("bulk-apply-all").click()
  await dialog.getByTestId("bulk-apply-review").click()
  await dialog.getByTestId("bulk-apply-apply").click()
  await expect.poll(() => writes.length).toBe(1)

  await page.goto("/nodes")
  const receipt = page.getByTestId("bulk-apply-receipt")
  await expect(receipt).toContainText(`${THEME}: 1 skipped, 1 not attempted, 1 outcome unknown.`)
  await receipt.getByRole("button", { name: SHOW_NODES }).click()

  const outcomes = receipt.getByTestId("bulk-apply-receipt-node")
  await expect(outcomes).toHaveText([`${LAB.label}${OUTCOME_LABELS.skipped}`, `${NAS.label}${OUTCOME_LABELS.not_attempted}`, `${GPU.label}${OUTCOME_LABELS.unknown}`])
  await expect(receipt).not.toContainText(LIGHT)
})

test("a group's box chooses every setting in it, the search and group label stay in sight, and each node takes both changes in one write", async ({ page }) => {
  const writes = await fleet(page, [{ ...GPU }, { ...LAB, theme: null }])
  await signIn(page)
  await page.goto("/nodes")
  const main = page.getByRole("main")
  for (const node of [GPU, LAB]) await main.getByRole("checkbox", { name: selectNode(node.label), exact: true }).click()
  await page.getByTestId("nodes-apply-setting").click()
  const dialog = page.getByTestId("bulk-apply-dialog")
  const group = groupOf(dialog, THEME)
  const toggle = group.getByTestId("bulk-apply-group-toggle")

  await choice(dialog, THEME).getByRole("checkbox").click()
  await expect(toggle).toHaveAttribute("aria-checked", "mixed")
  await toggle.click()
  await expect(toggle).toHaveAttribute("aria-checked", "true")
  const chosen = await group.getByTestId("bulk-apply-choice").getByRole("checkbox", { disabled: false }).count()
  await expect(dialog.getByTestId("bulk-apply-selected")).toHaveText(chosenCount("setting", chosen))

  const body = dialog.locator('[data-slot="dialog-body"]')
  const search = dialog.getByTestId("bulk-apply-search-bar")
  await body.evaluate((element) => { element.scrollTop = element.scrollHeight / 2 })
  await expect(search).toHaveAttribute("data-stuck", "")
  const [bodyBox, searchBox] = [await body.boundingBox(), await search.boundingBox()]
  expect(Math.abs(searchBox!.y - bodyBox!.y)).toBeLessThanOrEqual(1)
  const label = dialog.locator('[data-testid="bulk-apply-group"] [data-slot="sticky"][data-stuck]')
  await expect(label).toHaveCount(1)
  expect(Math.abs((await label.boundingBox())!.y - (searchBox!.y + searchBox!.height))).toBeLessThanOrEqual(1)

  const scrolled = () => body.evaluate((element) => element.scrollTop)
  const before = await scrolled()
  const field = search.getByRole("searchbox")
  await field.pressSequentially("  ")
  await expect(field).toHaveValue("  ")
  expect(await scrolled()).toBe(before)

  await body.evaluate((element) => { element.scrollTop = 0 })
  await dialog.getByTestId("bulk-apply-next").click()
  await dialog.getByTestId("bulk-apply-review").click()
  await expect(dialog.getByTestId("bulk-apply-changes")).toContainText(INPUT_LINES)
  await dialog.getByTestId("bulk-apply-apply").click()

  await expect(dialog.getByTestId("bulk-apply-summary")).toHaveText("2 saved")
  const edits = { edits: [{ op: "set", key: INPUT_LINES, value: LINES }, { op: "set", key: THEME, value: LIGHT }] }
  expect(writes.map((write) => [write.node, write.body]).sort()).toEqual([[GPU.label, edits], [LAB.label, edits]].sort())
})

test("a setting stepped back to from the keyboard comes out from under the search and its group's label", async ({ page }) => {
  await fleet(page, [{ ...GPU }])
  await signIn(page)
  await page.goto("/nodes")
  await page.getByRole("main").getByRole("checkbox", { name: selectNode(GPU.label), exact: true }).click()
  await page.getByTestId("nodes-apply-setting").click()

  await stepBackUnderHeaders(page, choice(page.getByTestId("bulk-apply-dialog"), STALE_READ_CHECK).getByRole("checkbox"))
})

test("strategy fields of several providers go to a node, one provider at a time on the revision the last write answered", async ({ page }) => {
  const writes = await fleet(page, [{ ...GPU }])
  await signIn(page)
  await page.goto("/nodes")
  await page.getByRole("main").getByRole("checkbox", { name: selectNode(GPU.label), exact: true }).click()
  await page.getByTestId("nodes-apply-strategy").click()
  const dialog = page.getByTestId("bulk-apply-dialog")
  await groupOf(dialog, "anthropic/strategy").getByTestId("bulk-apply-group-toggle").click()
  await choice(dialog, "openai/strategy").getByRole("checkbox").click()
  await expect(groupOf(dialog, "openai/strategy").getByTestId("bulk-apply-group-toggle")).toHaveAttribute("aria-checked", "mixed")
  await expect(dialog.getByTestId("bulk-apply-selected")).toHaveText(chosenCount("strategy", 4))
  await dialog.getByTestId("bulk-apply-next").click()
  await dialog.getByTestId("bulk-apply-review").click()
  await expect(dialog.getByTestId("bulk-apply-changes")).toContainText(STRATEGY_LABELS.paced)
  await dialog.getByTestId("bulk-apply-apply").click()

  await expect(result(page, GPU)).toHaveAttribute("data-outcome", "saved")
  expect(writes).toEqual([
    { node: GPU.label, ifMatch: '"1"', body: { strategy: "ordered" } },
    { node: GPU.label, ifMatch: '"2"', body: { strategy: "paced" } },
  ])
})
