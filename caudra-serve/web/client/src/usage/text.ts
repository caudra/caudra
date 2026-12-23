import type { ProviderNames } from "@/usage/api"
import type { BreakdownKey, ChartSplit, Measure, Payer, Range, Scale } from "@/usage/query"

export const USAGE = "Usage"
export const USAGE_DETAIL = "Spend, model speed, and task efficiency on this server and the nodes it manages."
export const RANGE = "Range"
export const MEASURE = "Measure"
export const PAYER = "Paid by"
export const SPLIT_BY = "Split by"
export const PROJECT = "Project"
export const ALL_PROJECTS = "All projects"
export const WORKTREE = "Worktree"
export const ALL_WORKTREES = "All worktrees"
export const MAIN_CHECKOUT = "Main checkout"
export const NODES = "Nodes"
export const ALL_NODES = "All nodes"
export const REFRESH = "Refresh"
export const OTHER = "Other"
export const LOADING_USAGE = "Loading usage…"
export const UPDATING = "Updating…"
export const NO_USAGE = "No usage in this range."
export const NO_MATCHING_USAGE = "No usage matches these filters."
export const NO_PRICED_USAGE = "No turn in this range has a recorded price."
export const NO_BILLED_USAGE = "No billed spend in this range."
export const NO_COVERED_USAGE = "No covered spend in this range."
export const NOTHING_READ = "No machine answered, so there is no usage to show."
/** Between an endpoint's class and its name in the key its spend is filed under, such as `decisions:ninfer`. */
const ENDPOINT_SEPARATOR = ":"
export const UNKNOWN_PROVIDER_ACCOUNT = "Unknown provider account"
export const CAPPED = "Each node reports its top 50 rows. The rest count under Other."
export const CHART_CAPPED = "Each node reports its top 50 keys. The rest count under Other."
export const CLEAR_FILTERS = "Clear filters"
export const VIEW_AS_TABLE = "View as table"
export const VIEW_AS_CHART = "View as chart"
export const SHOW_FEWER = "Show fewer"
export const showAll = (count: number) => `Show all ${count}`
export const removeFilter = (name: string, value: string) => `Remove filter ${name} ${value}`

/** What a provider's usage from before Caudra tracked accounts is filed under, as `provider/` with no account. */
export const NO_ACCOUNT = "no account recorded"

/** A provider key by the provider's name, and a provider account key as the name and the account, or as
 * {@link NO_ACCOUNT} when the key has none. Every other key, and a provider `names` does not know, stays as the ledger
 * keyed it. */
export function providerKeyLabel(label: string, dimension: BreakdownKey | ChartSplit, names: ProviderNames): string {
  if (dimension === "provider") return names[label] ?? label
  if (dimension !== "provider_account" && dimension !== "model") return label
  const at = label.indexOf("/")
  const prefix = label.slice(0, at)
  const name = names[prefix]
  if (dimension === "provider_account" && at > 0 && at === label.length - 1) return `${name ?? prefix} · ${NO_ACCOUNT}`
  // A model keeps its provider's slug, and only an endpoint's model, filed under `<class>:<name>`, takes its name.
  if (at < 0 || name === undefined || (dimension === "model" && !prefix.includes(ENDPOINT_SEPARATOR))) return label
  return `${name} · ${label.slice(at + 1)}`
}

/** What a screen reader hears after an endpoint's name, which the table shows indented under its provider. */
export const nestedUnder = (provider: string) => `, counted under ${provider}`

export const RANGE_LABELS: Record<Range, string> = { "24h": "24h", "7d": "7d", "30d": "30d", "90d": "90d", "12m": "12m", all: "All" }
export const RANGE_NAMES: Record<Range, string> = { "24h": "24 hours", "7d": "7 days", "30d": "30 days", "90d": "90 days", "12m": "12 months", all: "all time" }
export const MEASURE_LABELS: Record<Measure, string> = { cost: "Cost", tokens: "Tokens", turns: "Turns" }
export const PAYER_LABELS: Record<Payer, string> = { billed: "Billed", covered: "Covered" }
export const PAYER_DETAILS: Record<Payer, string> = {
  billed: "Spend billed at API prices",
  covered: "Spend subscriptions covered, at API prices. Nothing was billed. Caudra never adds it to billed spend.",
}
export const BREAKDOWN_LABELS: Record<BreakdownKey, string> = { model: "Model", provider: "Provider", provider_account: "Provider account", purpose: "Purpose", project: PROJECT, worktree: WORKTREE, node: "Node" }
export const SPLIT_LABELS: Record<ChartSplit, string> = { ...BREAKDOWN_LABELS, token_type: "Token type" }
export const TOKEN_TYPE_LABELS: Record<string, string> = { input: "Input", output: "Output", cache_read: "Cache read", cache_creation: "Cache write" }

export const BILLED = "Billed"
export const COVERED = "Covered by subscriptions"
export const COVERED_SHORT = "Covered"
export const TOKENS = "Tokens"
export const TURNS = "Turns"
export const CACHE_HIT = "Cache hit"
export const CACHE_HIT_DETAIL = "Share of prompt tokens read from the cache"
export const cacheHit = (share: string) => `${share} cache hit`
export const unpriced = (count: string) => `${count} without a price`
export const UNPRICED_DETAIL = "A turn has no price when its model is missing from the price table, so the totals understate by an unknown amount."
export const COVERED_DETAIL = "What subscriptions covered, at API prices. Nothing was billed."
export const PREVIOUS_PERIOD = "against the previous period of the same length"
export const NOTHING_BEFORE = "Nothing in the previous period"

export const BREAKDOWNS_TITLE = "Breakdown"
export const SHARE = "Share"
export const NAME = "Name"
export const shareOf = (label: string, share: string) => `${label} at ${share}`
export const onNode = (name: string, node: string) => `${name} on ${node}`

export const PERIOD = "Period"
export const TOTAL = "Total"
export const weekOf = (day: string) => `Week of ${day}`
export const chartTitle = (measure: Measure, payer: Payer, split: ChartSplit) =>
  `${MEASURE_LABELS[measure]}${measure === "cost" ? ` (${PAYER_LABELS[payer].toLowerCase()})` : ""} by ${SPLIT_LABELS[split].toLowerCase()}`
export const chartLegend = (title: string) => `${title} legend`
export const SHOW_EVERY_SERIES = "Show all"
export const LEGEND_HINT = "Click a legend entry to hide or show it."
export const LEGEND_FILTER_HINT = "Click a legend entry to hide or show it, or a bar to filter by it."
export const SCALE = "Scale"
export const SCALE_LABELS: Record<Scale, string> = { amount: "Absolute", share: "100%" }
export const SCALE_DETAILS: Record<Scale, string> = { amount: "Each period's amounts", share: "Each visible key's share of its period" }
export const SHARES_SUMMARY = "Bars show each visible key's share of its period, adding up to 100%."

export const TOP_SESSIONS = "Top sessions"
export const TOP_SESSIONS_DETAIL = "Sessions whose last activity falls in the range, costliest first. Each row shows the session's whole total, not only what it spent in the range."
export const SESSION_FILTERS = "Only the project and worktree filters narrow this list on each node."
export const NO_SESSIONS = "No session with recorded usage was active in this range."
export const SESSION = "Session"
export const UNTITLED = "Untitled session"
export const MODEL = "Model"
export const NODE = "Node"
export const LAST_ACTIVE = "Last active"
export const SESSION_BILLED = "Session billed"
export const SESSION_COVERED = "Session covered"
export const SESSION_TOKENS = "Session tokens"
export const OPEN_SESSION = "Open session"
export const BY_MODEL = "By model"
export const BY_PURPOSE = "By purpose"
export const LOADING_SESSION = "Loading session…"
export const SESSION_DETAIL = "The spend and tokens this session recorded."
export const NO_PRICE = "No price"

export const COMPUTERS = "Computers"
export const COMPUTERS_DETAIL = "What sessions inside computers spent on your models. The totals above count it too."
export const COMPUTER_COLUMNS = { computer: "Computer", requests: "Requests", tokens: "Tokens", billed: "Billed", covered: "Covered", held: "Cost unknown" } as const
export const HELD_DETAIL = "The most that requests may have cost when their real cost is not known, such as a request that was cut off. It counts toward the computer's limits, but not toward billed spend."
export const upTo = (cost: string) => `up to ${cost}`
export const DELETED_COMPUTER = "Deleted computer"
export const paidBy = (node: string) => `Models of ${node}`

export const WARMING = "Cache warming"
export const WARMING_DETAIL = "Resends a request just before its prompt cache expires, so the next one reads it. While off, rows estimate what it would save."
export const ESTIMATED = "estimated if enabled"
export const WARMING_COLUMNS = { mode: "Mode", episodes: "Episodes", warms: "Warms", cost: "Cost", saved: "Saved", net: "Net", hit: "Hit" } as const
export const uncalibrated = (cost: string) => `${cost} of estimated savings left out: too few cache hits observed on that model yet.`
export const OUTCOME_LABELS: Record<string, { label: string; detail: string }> = {
  saved: { label: "Saved", detail: "The cache would have expired, and the next request read it" },
  marginal: { label: "Marginal", detail: "The next request read the cache near its expiry, where it might have hit without a warm. Never counted as saved" },
  unneeded: { label: "Unneeded", detail: "The next request came before the cache expired, so no warm was needed" },
  missed: { label: "Missed", detail: "The next request missed the cache although the warms kept it" },
  lapsed: { label: "Lapsed", detail: "Warming stopped, and the next request came after the cache expired" },
  unused: { label: "Unused", detail: "No next request read the prompt: the run ended, the conversation changed, or the session closed" },
  wrote: { label: "Wrote", detail: "A warm wrote a new cache entry instead of refreshing the existing one" },
}

export const coverageSummary = (included: number, total: number) => `${included} of ${total} ${total === 1 ? "node" : "nodes"} included`
export const INCLUDED = "Included"
export const COVERAGE_DETAIL = "Each machine is read live. One that is offline or cannot report usage stays out of every number on this page."

export const MERGE_INTO = "Merge into…"
export const MERGE_USAGE = "Merge usage"
export const mergeDetail = (name: string, kind: string) => `This node no longer has the ${kind} ${name}. Move its recorded usage to a name it has now. The node backs up every row it changes first.`
export const MERGE_NODE = "Node"
export const MERGE_TARGET = "Move to"
export const PICK_TARGET = "Pick a name"
export const SUGGESTED = "suggested"
export const NO_TARGETS = "This node has no current name of the same kind to move the usage to."
export const LOADING_TARGETS = "Loading names…"
export const MERGE_MODEL = "Only models matching"
export const MERGE_MODEL_HINT = "Leave empty to move every model. A glob such as claude-* moves only the models it matches."
export const PLANNING = "Counting what would move…"
export const WOULD_MOVE = "Would move"
export const TABLE = "Table"
export const ROWS = "Rows"
export const MERGE = "Merge"
export const MERGING = "Merging…"
export const CANCEL = "Cancel"
export const CLOSE = "Close"
export const merged = (rows: number) => `Moved ${rows} ${rows === 1 ? "row" : "rows"}.`
export const backedUp = (name: string) => `Backup on the node: ${name}. To undo the merge, run caudra usage undo ${name} on that node.`

export const QUOTA = "Quota"
export const lowestQuota = (percent: string) => `Lowest quota left: ${percent}`
export const quotaOf = (providerAccount: string, node: string | null) => (node === null ? providerAccount : `${providerAccount} on ${node}`)

/** The words a chart's summary reads to a screen reader. */
export const chartSummary = (title: string, range: string, total: string, peak: string | null) =>
  `${title} over ${range}: ${total} in all${peak === null ? "" : `, most on ${peak}`}.`
export const shareSummary = (dimension: string, top: string | null) => (top === null ? `No ${dimension.toLowerCase()} shares.` : `Shares by ${dimension.toLowerCase()}, largest ${top}.`)
