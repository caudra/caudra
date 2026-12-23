import { expect, test } from "bun:test"

import { loginRisks, quotaRisks, STALE_MS, type QuotaMachine } from "@/attention/quota-model"
import type { FleetHubProviderAccount } from "@/hub-provider-accounts/api"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { ProviderAccount, ProviderAccountPool } from "@/provider-accounts/api"
import { PROVIDER } from "@/provider-accounts/fixture"
import { testNodeId } from "@/test/ids"

const A = testNodeId("a")
const B = testNodeId("b")
const NOW = Date.parse(PROVIDER.accounts[0]!.observed_at!)
const HUB = "Studio"
const ISO = (at: number) => new Date(at).toISOString()
const SHORT = { label: "short", config_name: "5h", resets_at: ISO(NOW + 100), used_percent: 99.8 }
const WEEKLY = { label: "weekly opus", config_name: "weekly", model_scope: "opus", used_percent: 91, resets_at: ISO(NOW + 200) }
const LENT = { name: "lent-slot", hub_provider_account: "work" }
const VAULT: FleetHubProviderAccount = {
  provider: PROVIDER.provider, provider_name: PROVIDER.name, provider_account: "work", kind: "subscription", leasable: true,
  nodes: [A, B], readings: [], switch_below: 5, prefer_below: 20, windows: ["weekly"],
  hub_reading: { state: "read", reading: false, stale: false, observed_at_ms: NOW + 1, windows: [WEEKLY] },
}
function machine(node: NodeId, account: Partial<ProviderAccount> = {}, pool: Partial<ProviderAccountPool> = {}): QuotaMachine {
  const accounts = [{ ...PROVIDER.accounts[0]!, windows: [SHORT, WEEKLY], ...account }]
  return { node, label: node, accounts: { providers: [{ ...PROVIDER, accounts, ...pool }] }, stale: false }
}

test("strict fractional tiers and both resets follow saved policy, not the label or the aggregate for unscoped models", () => {
  const list = [machine(A)]
  const risks = (now: number) => quotaRisks(list, [], HUB, false, now)
  const first = risks(NOW)[0]!
  expect(first).toMatchObject({ window: SHORT.label, spent: true, resetsAt: NOW + 100, observedAt: NOW, stale: false })
  expect(first.left).toBeCloseTo(0.2)
  expect(risks(NOW + 100)[0]).toMatchObject({ key: first.key, window: WEEKLY.label, spent: false, left: 9 })
  expect(risks(NOW + 200)).toEqual([])
  expect(quotaRisks([machine(A, { state: "healthy" }, { windows: ["weekly"], switch_below: 10 })], [], HUB, false, NOW)[0]).toMatchObject({ window: WEEKLY.label, spent: true })
  expect(quotaRisks([machine(A, {}, { windows: ["short"] })], [], HUB, false, NOW)).toEqual([])
})

test("legacy fallback never invents a window, promotes a rate limit, or substitutes fetch time", () => {
  const old = { windows: PROVIDER.accounts[0]!.windows }
  const legacy = quotaRisks([machine(A, old)], [], HUB, false, NOW + STALE_MS)[0]
  expect(legacy).toMatchObject({ node: A, window: null, resetsAt: Date.parse(old.windows[0]!.resets_at!), left: 12, stale: true, observedAt: NOW })
  const blocked = { ...old, left_percent: 90, state: "spent" as const, rate_limited_until: ISO(NOW + 1) }
  expect(quotaRisks([machine(A, blocked), machine(B, { kind: "api_key" }), machine(SELF_NODE, { state: "hub_unreachable" })], [], HUB, false, NOW)).toEqual([])
})

test("same name is not ownership; only actual affected borrowers share the freshest vault reading", () => {
  const local = machine(A)
  const lent = machine(A, LENT)
  const other = machine(B, LENT, { prefer_below: 8 })
  const own = machine(SELF_NODE)
  const risks = quotaRisks([own, lent, other, local], [VAULT], HUB, false, NOW)
  expect(risks).toHaveLength(2)
  expect(risks[0]).toMatchObject({ node: null, account: "work", machineLabel: HUB, left: 9, machines: [{ node: SELF_NODE, account: "work" }, { node: A, account: "work (hub)" }] })
  expect(risks[1]).toMatchObject({ node: A, account: "work" })
  expect(quotaRisks([machine(B, { ...LENT, observed_at: ISO(NOW + 2), windows: [{ ...WEEKLY, used_percent: 20 }] }), lent], [VAULT], HUB, false, NOW)).toEqual([])
  expect(quotaRisks([machine(A), machine(B)], [], HUB, false, NOW)).toHaveLength(2)
})

test("hub window filtering, lend-only, stale source and alias removal", () => {
  const hub = { ...VAULT, lend_only: true }
  expect(quotaRisks([], [{ ...VAULT, windows: ["5h"] }], HUB, false, NOW)).toEqual([])
  expect(quotaRisks([machine(SELF_NODE)], [{ ...hub, nodes: [] }], HUB, false, NOW)).toEqual([])
  expect(quotaRisks([machine(SELF_NODE), machine(A, LENT)], [hub], HUB, true, NOW)[0]).toMatchObject({ machines: [{ node: A, account: "work (hub)" }], stale: true })
  expect(quotaRisks([], [], HUB, false, NOW)).toEqual([])
})

test("only logins that end within three days are at risk, the nearest first", () => {
  const DAY = 24 * 60 * 60_000
  const at = (node: NodeId, endsAt: number, state: ProviderAccount["state"] = "healthy") => machine(node, { login_ends_at: ISO(endsAt), state })
  expect(loginRisks([machine(A), at(A, NOW + 3 * DAY + 1)], NOW)).toEqual([])
  expect(loginRisks([at(A, NOW + 3 * DAY), at(B, NOW - DAY, "signed_out")], NOW)).toMatchObject([
    { node: B, account: "work", endsAt: NOW - DAY, ended: true },
    { node: A, account: "work", endsAt: NOW + 3 * DAY, ended: false },
  ])
})
