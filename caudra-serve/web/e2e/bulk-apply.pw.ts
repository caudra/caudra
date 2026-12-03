import { expect, test, type Page, type Route } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

import { CHANGED_ON_NODE, DIFFERENT_KEPT, OFFLINE_NOT_ATTEMPTED } from "../client/src/bulk/apply"
import { OUTCOME_LABELS } from "../client/src/bulk/outcomes"
import { STRATEGY_LABELS } from "../client/src/accounts/pool"
import { applyKeyLabel, SHOW_NODES } from "../client/src/bulk/words"
import { selectNode } from "../client/src/nodes/fleet"

const exec = promisify(execFile)
const NODES = "/api/nodes"
const SELF_SETTINGS = "/api/n/self/manage/settings"
const SELF_ACCOUNTS = "/api/n/self/manage/accounts"
const THEME = "ui.theme"
const LIGHT = "light"
const STALE = 412
const OPERATIONS = ["settings.read", "settings.write", "accounts.read", "accounts.write"]

/** A paired node behind the hub, holding a theme and a strategy, refusing its first `stale` writes as changed, and
 * never answering a write while `hold` is set. */
interface FakeNode {
  hold?: boolean
  id: string
  label: string
  online: boolean
  theme: string | null
  strategy: "drain" | "ordered" | "paced"
  revision: number
  stale: number
}

const GPU: FakeNode = { id: "g".repeat(43), label: "gpu", online: true, theme: null, strategy: "drain", revision: 1, stale: 0 }
const LAB: FakeNode = { id: "l".repeat(43), label: "lab", online: true, theme: "solarized", strategy: "paced", revision: 1, stale: 0 }
const NAS: FakeNode = { id: "n".repeat(43), label: "nas", online: false, theme: null, strategy: "drain", revision: 1, stale: 0 }

function paired(node: FakeNode) {
  return {
    id: node.id, label: node.label, kind: "remote", online: node.online, managed: true, no_manage: false, instances: [], sessions: { total: 0, offline: 0 },
    scopes: [], created_at: null, last_seen: null, revoked_at: null,
  }
}

const envelope = (theme: string | null) => ({
  stored: theme === null ? null : { state: "value", value: theme }, effective: { state: "value", value: theme ?? "dark" },
  source: theme === null ? "default" : "global", locked_by: null, revision: "1", applies: "now", env_invalid: false,
})

function accounts(node: FakeNode) {
  return {
    revision: String(node.revision),
    across: [],
    providers: [{
      provider: "anthropic", name: "Anthropic", auto: true, overridden: false, locked_by: null, strategy: node.strategy, switch_below: 5, prefer_below: 20,
      windows: null, next: null, selection: "auto", effective_selection: "auto", accounts: [],
    }],
  }
}

async function signIn(page: Page) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
}

/** Pairs `nodes` with the hub, which stores a light theme and the ordered strategy, and answers every write. */
async function fleet(page: Page, nodes: FakeNode[]) {
  const writes: { node: string; ifMatch: string | undefined; body: unknown }[] = []
  await page.route((url) => url.pathname === NODES, (route) => route.fulfill({ json: nodes.map(paired) }))
  await page.route((url) => url.pathname === SELF_SETTINGS, async (route) => {
    if (route.request().method() !== "GET") return route.fallback()
    const real = await (await route.fetch()).json()
    return route.fulfill({ json: { ...real, settings: { ...real.settings, [THEME]: envelope(LIGHT) } } })
  })
  await page.route((url) => url.pathname === SELF_ACCOUNTS, (route) => route.fulfill({ json: accounts({ ...GPU, strategy: "ordered" }) }))
  for (const node of nodes) {
    await page.route((url) => url.pathname.startsWith(`/api/n/${node.id}/manage/`), async (route: Route) => {
      const request = route.request()
      const path = new URL(request.url()).pathname
      if (!node.online) return route.fulfill({ status: 503, body: "This node is paired but not linked now" })
      if (path.endsWith("/capabilities")) return route.fulfill({ json: { version: 1, operations: OPERATIONS } })
      if (request.method() === "GET" && path.endsWith("/settings")) return route.fulfill({ json: { revision: String(node.revision), project: null, settings: { [THEME]: envelope(node.theme) } } })
      if (request.method() === "GET") return route.fulfill({ json: accounts(node) })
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
        node.theme = body.edits[0].value
        return route.fulfill({ json: { revision: String(node.revision), changed: [{ key: THEME, applies: "now" }] } })
      }
      node.strategy = body.strategy
      return route.fulfill({ json: { revision: String(node.revision), applies: "now" } })
    })
  }
  return writes
}

const result = (page: Page, node: FakeNode) => page.getByTestId("bulk-apply-result").and(page.locator(`[data-node="${node.id}"]`))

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
  await dialog.getByRole("radio", { name: new RegExp(`${THEME.replace(".", "\\.")} = `) }).check()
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
  await page.goto("/nodes/self/accounts")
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
