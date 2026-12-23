import type { FleetHubProviderAccount } from "@/hub-provider-accounts/api"
import { freshestReading } from "@/hub-provider-accounts/text"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { ProviderAccount, ProviderAccountPool, ProviderAccounts } from "@/provider-accounts/api"
import { providerAccountName, quotaTier, type Thresholds } from "@/provider-accounts/usage"

// caudra_providers::provider_accounts::QUOTA_STALE
export const STALE_MS = 10 * 60_000
// caudra_providers::provider_accounts::LOGIN_ENDS_SOON
const LOGIN_ENDS_SOON_MS = 3 * 24 * 60 * 60_000
const FULL = 100

export type QuotaRisk = {
  key: string
  provider: string
  providerName: string
  account: string
  node: NodeId | null
  machines: { node: NodeId; account: string }[]
  machineLabel: string
  left: number
  spent: boolean
  window: string | null
  resetsAt: number | null
  observedAt: number | null
  stale: boolean
}

/** An account's login that only a new sign-in on `node` keeps working. */
export type LoginRisk = Pick<QuotaRisk, "key" | "provider" | "providerName" | "account" | "machineLabel"> & {
  node: NodeId
  endsAt: number
  ended: boolean
}

export interface QuotaMachine {
  node: NodeId
  label: string
  accounts: ProviderAccounts
  stale: boolean
}

type Policy = Thresholds & Pick<ProviderAccountPool, "windows">
type Limit = Pick<QuotaRisk, "left" | "window" | "resetsAt" | "spent">
interface Reading {
  observedAt: number | null
  stale: boolean
  windows: { label: string; name: string | null | undefined; used: number; reset: number | null }[]
}
interface Owner {
  key: string
  provider: string
  providerName: string
  node: NodeId | null
  machineLabel: string
  account: string
  reading?: Reading
  hub?: FleetHubProviderAccount
  aliases: { node: NodeId; account: ProviderAccount; pool: ProviderAccountPool; stale: boolean }[]
}

function watched(reading: Reading, policy: Policy, now: number): Limit | null {
  let limit: Limit | null = null
  for (const { name, label, reset, used } of reading.windows) {
    if (reset !== null && reset <= now) continue
    if (policy.windows && (name == null || !policy.windows.includes(name))) continue
    const tier = quotaTier(used, policy)
    const left = Math.max(0, FULL - used)
    if (tier !== "healthy" && (!limit || left < limit.left)) limit = { left, spent: tier === "spent", window: label, resetsAt: reset }
  }
  return limit
}

const timestamp = (value: string | null) => value === null ? null : Date.parse(value)

/** Without policy metadata only the node can say which windows count. A temporary block can also set
 * the spent tier; never promote the block itself or guess which of several windows caused it. */
function aggregate(account: ProviderAccount, policy: Policy, now: number): Limit | null {
  const left = account.left_percent
  if (left === null || (account.state !== "low" && account.state !== "spent")) return null
  const tier = quotaTier(FULL - left, policy)
  if (tier === "healthy") return null
  const [single] = account.windows
  const resetsAt = single && account.windows.length === 1 ? timestamp(single.resets_at) : null
  if (resetsAt !== null && resetsAt <= now) return null
  if (account.windows.length > 1 && account.windows.every(w => w.resets_at !== null && Date.parse(w.resets_at) <= now)) return null
  return { left, spent: tier === "spent" && account.state === "spent", resetsAt, window: null }
}

function fromMachine(account: ProviderAccount, stale: boolean): Reading {
  return {
    observedAt: timestamp(account.observed_at),
    stale: stale || (account.reading_age_secs !== null && account.reading_age_secs * 1000 >= STALE_MS),
    windows: account.windows.map(w => ({ label: w.label, name: w.config_name, used: w.used_percent, reset: timestamp(w.resets_at) })),
  }
}

function fromHub(hub: FleetHubProviderAccount, stale: boolean): Reading | undefined {
  const latest = freshestReading(hub)
  if (!latest) return undefined
  const { reading } = latest
  return {
    observedAt: reading.observed_at_ms,
    stale: stale || ("stale" in reading && reading.stale),
    windows: reading.windows.map(w => ({ label: w.label, name: w.config_name, used: w.used_percent, reset: w.resets_at_ms ?? null })),
  }
}

function risk(owner: Owner, now: number, hubStale: boolean): QuotaRisk | null {
  const { key, provider, providerName, node, machineLabel, account, aliases, hub, reading } = owner
  if (!reading) return null
  const { observedAt } = reading
  const self = aliases.find(alias => alias.node === SELF_NODE)
  const lendOnly = hub?.lend_only ?? self?.account.lend_only
  const machines: QuotaRisk["machines"] = []
  let limit: Limit | null = null
  let stale = reading.stale || observedAt === null || observedAt + STALE_MS <= now || (!!hub && hubStale)
  // The self listing and vault describe the same pool. Prefer the node's saved policy when available.
  const borrowers = aliases.some(alias => alias.node !== SELF_NODE)
  if (hub && ((!self && !lendOnly) || (lendOnly && !borrowers && hub.nodes.length > 0))) limit = watched(reading, hub, now)
  for (const alias of aliases) {
    if (alias.account.lend_only || (alias.node === SELF_NODE && lendOnly)) continue
    const legacy = !alias.account.windows.length || alias.account.windows.some(w => w.config_name === undefined)
    const local = legacy && timestamp(alias.account.observed_at) === observedAt
      ? aggregate(alias.account, alias.pool, now)
      : watched(reading, alias.pool, now)
    if (!local) continue
    stale ||= alias.stale
    machines.push({ node: alias.node, account: providerAccountName(alias.account) })
    if (!limit || local.left < limit.left || (local.left === limit.left && local.spent)) limit = local
  }
  if (!limit) return null
  return { key, provider, providerName, node, account, machineLabel, machines, observedAt, stale, ...limit }
}

/** Compare observations, not the times the HTTP replies arrived. Only explicit loans from this vault and
 * the vault's own machine share an identity. A machine's local account can have exactly the same name. */
export function quotaRisks(machines: QuotaMachine[], inventory: FleetHubProviderAccount[] | undefined, hubLabel: string, hubStale: boolean, now: number, hubId?: string): QuotaRisk[] {
  const owners = new Map<string, Owner>()
  const keyOf = (node: NodeId, provider: string, name: string) => JSON.stringify(["quota", node, provider, name])
  for (const hub of inventory ?? []) {
    if (hub.kind !== "subscription") continue
    const key = keyOf(SELF_NODE, hub.provider, hub.provider_account)
    owners.set(key, {
      key, provider: hub.provider, providerName: hub.provider_name, node: null, account: hub.provider_account,
      machineLabel: hubLabel, hub, reading: fromHub(hub, hubStale), aliases: [],
    })
  }
  for (const { accounts, node, label, stale } of machines) {
    for (const pool of accounts.providers) {
      for (const account of pool.accounts) {
        if (account.kind !== "subscription" || account.state === "signed_out" || account.state === "hub_unreachable") continue
        const lent = account.hub_provider_account
        const vault = owners.get(keyOf(SELF_NODE, pool.provider, lent ?? account.name))
        const thisHub = lent !== undefined && hubId && account.pin === `hub:${hubId}/${lent}`
        const assigned = lent !== undefined && vault?.hub?.nodes.includes(node) && (!hubId || !account.pin || thisHub)
        if (thisHub && inventory && !assigned) continue
        const key = assigned && vault ? vault.key : keyOf(node, pool.provider, account.name)
        let owner = owners.get(key)
        if (!owner) {
          owner = { key, provider: pool.provider, providerName: pool.name, node, account: providerAccountName(account), machineLabel: label, aliases: [] }
          owners.set(key, owner)
        }
        owner.aliases.push({ node, pool, account, stale })
        const reading = fromMachine(account, stale)
        if (!owner.reading || (reading.observedAt ?? 0) > (owner.reading.observedAt ?? 0)
          || (reading.observedAt === owner.reading.observedAt && reading.windows[0]?.name !== undefined && owner.reading.windows[0]?.name === undefined)) owner.reading = reading
      }
    }
  }
  return [...owners.values()].flatMap(owner => risk(owner, now, hubStale) ?? [])
}

/** Logins that ended or end soon, the nearest end first. A lent account says nothing here, since its hub signs in to it. */
export function loginRisks(machines: QuotaMachine[], now: number): LoginRisk[] {
  const risks: LoginRisk[] = []
  for (const { accounts, node, label } of machines) {
    for (const { provider, name, accounts: listed } of accounts.providers) {
      for (const account of listed) {
        if (account.login_ends_at === undefined) continue
        const endsAt = Date.parse(account.login_ends_at)
        if (endsAt - now > LOGIN_ENDS_SOON_MS) continue
        risks.push({
          key: JSON.stringify(["login", node, provider, account.name]), provider, providerName: name, account: account.name,
          node, machineLabel: label, endsAt, ended: account.state === "signed_out" || endsAt <= now,
        })
      }
    }
  }
  return risks.sort((a, b) => a.endsAt - b.endsAt)
}
