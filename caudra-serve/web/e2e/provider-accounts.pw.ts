import { expect, test } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

import { NODE_INCOMPATIBLE, NODE_OFFLINE, NOT_MANAGED } from "../client/src/provider-accounts/fleet"
import { NODE_NO_PROVIDER_ACCOUNTS } from "../client/src/provider-accounts/usage"
import { testNodeId } from "../client/src/test/ids"
import { openSettings } from "./settings"

const exec = promisify(execFile)
const NODES = "/api/nodes"
const NODE_PROVIDER_ACCOUNTS = /^\/api\/n\/(node_[0-9a-z]{26})\/manage\/provider-accounts(\/refresh)?$/
const GPU = testNodeId("gpu")
const OLD = testNodeId("old")
const NAS = testNodeId("nas")
const WORK = testNodeId("work")
const ACCEPTED = 202
const WINDOW_USED = "5h · 40% used"
const PROVIDERS = {
  providers: [{
    provider: "anthropic", name: "Anthropic", auto: true, overridden: false, switch_below: 5, prefer_below: 20,
    accounts: [{
      name: "gpu-max", kind: "subscription", state: "healthy", pinned: false, fallback: false, plan: "max", left_percent: 60,
      windows: [{ label: "5h", used_percent: 40, resets_at: null }], observed_at: null, reading_age_secs: 30, rate_limited_until: null,
    }],
  }],
}

function paired(id: string, label: string, online: boolean, managed: boolean, incompatible = false) {
  return {
    id, label, kind: "remote", online, managed, no_manage: false, incompatible, instances: [], sessions: { total: 0, offline: 0 }, scopes: [],
    created_at: null, last_seen: null, revoked_at: null,
  }
}

test("Provider accounts lists the server's own accounts and each managed node's beside it, never adding them up", async ({ page }) => {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  const refreshed: string[] = []
  await page.route((url) => url.pathname === NODES, (route) => route.fulfill({
    json: [paired(GPU, "gpu", true, true), paired(OLD, "old", false, true, true), paired(NAS, "nas", false, true), paired(WORK, "work", true, false)],
  }))
  await page.route((url) => NODE_PROVIDER_ACCOUNTS.test(url.pathname), (route) => {
    const [, node, refresh] = NODE_PROVIDER_ACCOUNTS.exec(new URL(route.request().url()).pathname)!
    if (refresh) {
      refreshed.push(node!)
      return route.fulfill({ status: ACCEPTED })
    }
    return route.fulfill({ json: node === GPU ? PROVIDERS : { providers: [] } })
  })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()

  await openSettings(page)
  await page.getByTestId("open-provider-accounts").click()
  const dialog = page.getByRole("dialog", { name: "Provider accounts", exact: true })
  await expect(dialog.getByTestId("machine-provider-accounts")).toHaveCount(5)
  await expect(dialog.getByRole("region", { name: "gpu", exact: true })).toContainText(WINDOW_USED)
  await expect(dialog.getByRole("region", { name: "old", exact: true })).toContainText(NODE_INCOMPATIBLE)
  await expect(dialog.getByRole("region", { name: "nas", exact: true })).toContainText(NODE_OFFLINE)
  await expect(dialog.getByRole("region", { name: "work", exact: true })).toContainText(NOT_MANAGED)
  await expect(dialog.getByText(NODE_NO_PROVIDER_ACCOUNTS)).toHaveCount(0)

  await dialog.getByRole("button", { name: "Refresh", exact: true }).click()
  await expect.poll(() => refreshed.toSorted()).toEqual([GPU])
})
