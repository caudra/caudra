import { LEND_ONLY, readingAge } from "@/provider-accounts/usage"
import type { FleetHubProviderAccount, HubProviderAccountKind, HubReading, HubResource, Login, LoginChoice, LoginMethod, NodeOutcome, QuotaNote, QuotaReading } from "@/hub-provider-accounts/api"
import { heldConflict, variableRefused } from "@/env/text"
import { nodeRefusedMcp, unlendableText } from "@/mcp-servers/text"
import type { ModelClass } from "@/models/api"

const MS_PER_SECOND = 1000

export const METHOD_LABELS: Record<LoginMethod, string> = { subscription: "Subscription", device: "Device code", browser: "Browser", api_key: "API key" }
export const KEY_OPTIONAL = "Key optional"
/** Where a key a login saves stands among the provider's keys. `variable` is the one it falls back to, empty for none. */
export const apiKeyHint = (variable: string) =>
  `A saved key comes before the api_key in providers.toml${variable ? ` and the ${variable} variable` : ""}.`
export const SOURCE_LABELS: Record<LoginChoice["source"], string> = { built_in: "Built-in", custom: "Custom", catalog: "Catalog" }
export const KIND_LABELS: Record<HubProviderAccountKind, string> = { subscription: "Subscription", api_key: "API key", keyless: "No key" }
export const LOGIN_ENDED: Record<Exclude<Login["state"], "pending" | "in_progress" | "done">, string> = {
  cancelled: "The login was cancelled.",
  expired: "The login expired before it finished.",
  failed: "The login failed.",
}
export const SIGN_IN_AGAIN = "Sign in again"
export const SIGN_IN_REFUSED = "Sign-in refused"
export const signInAgainTitle = (account: string) => `Sign in again to ${account}`
export const signInAgainDetail = (account: string) => `Use the same account as before. The new sign-in replaces the one saved as ${account}.`
export const signedInAgainAs = (account: string) => `Signed in again as ${account}.`
export const SEND_AGAIN = "Send your message again."
export const OPEN_PROVIDERS = "Open Providers"
export const NO_READING = "No node has read its quota yet."
export const HUB_READER = "This server"
export const STALE = "Stale"
export const STALE_DETAIL = "Read more than 10 minutes ago. Refresh to read it again."
/** What the hub's own reading says while it holds no windows. */
export const HUB_READING_STATES: Record<Exclude<HubReading["state"], "read" | "failed">, string> = {
  not_read: "Not read yet. Refresh to read it.",
  unsupported: "The provider reports no quota for this account.",
}
export const READING_NOW = "Reading…"
export const NEVER_LENT = "Not lendable"
/** What This hub's row in Manage nodes says of an account. */
export const HUB_PROVIDER_ACCOUNT_WORDS = {
  review: { on: "Use on this hub", off: LEND_ONLY },
  result: { on: "Used on this hub", off: LEND_ONLY },
} as const
export const hubOwnProviderAccountsFailed = (reason: string) => `Could not read which of its accounts this hub uses, so Manage nodes may show This hub out of date: ${reason}`
export const NEVER_LENT_DETAIL = "This server lends a Copilot account only when its own GitHub sign-in got the token. This token came from gh, an environment variable, a paste, or an older sign-in. Sign in to GitHub again here to lend it."
export const COPILOT_REVOKE_NOTE = "Revoking this token on GitHub signs out this server too, and every node it lends the account to."
const COPILOT_PROVIDERS = new Set(["copilot", "copilot-enterprise"])
export const isCopilot = (provider: string) => COPILOT_PROVIDERS.has(provider)

/** The protocols a custom provider speaks, as providers.toml spells them. */
export const PROTOCOL_LABELS: Record<string, string> = {
  openai: "OpenAI Chat Completions",
  "openai-responses": "OpenAI Responses",
  anthropic: "Anthropic Messages",
  google: "Google Gemini",
}
export const sendsTo = (baseUrl: string) => `Sends to ${baseUrl}`
/** The most custom providers a node takes from the hub, as the hub's link bounds them. */
const MAX_HUB_PROVIDERS = 8
/** The most decision and embedding endpoints a node takes from the hub. */
const MAX_HUB_ENDPOINTS = 8
const REFUSALS: Record<string, string> = {
  slug_taken: "the node has a provider of its own under this name",
  unsupported_version: "the node runs a Caudra that reads another shape of provider",
  invalid_slug: "its name is not a valid provider name",
  invalid_name: "its name is empty or too long",
  unknown_protocol: "the node does not know its protocol",
  invalid_base_url: "its base URL is not one the node accepts",
  invalid_models: "it declares too many models, or a model name that is too long",
  invalid_definition: "it holds a field the node does not read",
  invalid_model_fields: "a model option is out of range, such as a context window, price, or reasoning level",
  invalid_purposes: "its fast or best models are not valid model names",
  invalid_default_model: "its default model is empty or too long",
  too_many_providers: `the node takes at most ${MAX_HUB_PROVIDERS} custom providers from this server`,
}
/** Why the node refused one of the hub's custom providers, for the node's accounts page. */
export const refusedBecause = (provider: string, code: string) => `The node refused ${provider}: ${REFUSALS[code] ?? code}.`

const ENDPOINT_REFUSALS: Record<string, string> = {
  name_taken: "it has an endpoint of its own by this name. Rename one of them to lend it",
  unsupported_version: "it runs a Caudra that reads another shape of endpoint",
  invalid_endpoint_name: "its name is not a valid endpoint name",
  invalid_base_url: "its base URL is not one the node accepts",
  invalid_definition: "its model name is empty or too long",
  unknown_protocol: "it does not know the endpoint's protocol",
  too_many_providers: `it takes at most ${MAX_HUB_ENDPOINTS} endpoints from this server`,
}
export const ENDPOINT_CLASS_LABELS: Record<ModelClass, string> = { decisions: "Decisions", embeddings: "Embeddings" }
export const USED_ON_THIS_HUB = "Used on this hub"
/** What This hub's row in Manage nodes says of one of its `kind` models. The hub uses one model of each class at a
 * time, so using this one replaces `current`, and turning it off leaves the class off. */
export const hubModelWords = (kind: ModelClass, current: string | null) => ({
  review: { on: current === null ? `Use for this hub's ${kind}` : `Use for this hub's ${kind} instead of ${current}`, off: `Turn off ${kind} on this hub` },
  result: { on: USED_ON_THIS_HUB, off: `${ENDPOINT_CLASS_LABELS[kind]} off on this hub` },
})
export const hubOwnModelsFailed = (reason: string) => `Could not read which models this hub uses, so Manage nodes shows no This hub row: ${reason}`
export const REFUSED = "Refused"
export function usedBy(hub: boolean | null, nodes: readonly string[]) {
  if (hub) return `${USED_ON_THIS_HUB}, lent to ${nodes.length ? nodes.join(", ") : "no node"}`
  if (nodes.length) return `Lent to ${nodes.join(", ")}`
  return hub === null ? "Not lent to any node" : "Not used on this hub or lent to any node"
}
/** Why the node refused one of the hub's model endpoints, for the node's Models tab. */
export const endpointRefusedBecause = (name: string, code: string) => `The node refused ${name}: ${ENDPOINT_REFUSALS[code] ?? code}.`

/** Why a node refused `resource`, from the node's own code, for a row about that node. */
export function nodeRefused(resource: HubResource, code: string) {
  if (resource.kind === "mcp") return nodeRefusedMcp(code)
  if (resource.kind === "variable") return variableRefused(code)
  return `The node refused it: ${(resource.kind === "provider_account" ? REFUSALS : ENDPOINT_REFUSALS)[code] ?? code}.`
}

export const OUTCOME_LABELS: Record<NodeOutcome["outcome"], string> = {
  assigned: "Assigned",
  already_assigned: "Already had it",
  removed: "Removed",
  not_assigned: "Did not have it",
  refused: "Refused",
  conflict: "Holds another entry",
}
const OUTCOME_REFUSALS: Record<string, string> = {
  not_managing: "This server does not manage the node.",
  unknown_node: "The node is no longer paired with this server.",
  unknown_provider_account: "This server no longer stores this account.",
  unknown_endpoint: "This server changed this model after the list was read. Close the dialog and open it again.",
  unknown_variable: "This server no longer keeps this entry. Close the dialog and open it again.",
  unknown_entry: "The hub library no longer keeps this entry. Close the dialog and open it again.",
  unknown_firewall_profile: "This hub no longer keeps this firewall profile. Close it and open it again.",
  unknown_mcp_server: "This server removed this MCP server, or changed how it signs in, after the list was read. Close the dialog and open it again.",
  too_many_provider_accounts: "The node's list would no longer fit in one link message. Take something else off the node first.",
}
const ENDPOINT_KEPT = "This server keeps this model to itself."

/** Why the hub refused a bulk change for one node, or null when it did not. */
export function outcomeReason(result: NodeOutcome): string | null {
  if (result.outcome === "conflict") return heldConflict(result.held?.label)
  if (result.outcome !== "refused") return null
  const code = result.code ?? ""
  if (code === "node_refused") return nodeRefused(result.resource, result.reason ?? "")
  if (code === "not_leasable") {
    if (result.resource.kind === "mcp") return unlendableText(result.reason, undefined)
    if (result.resource.kind === "provider_account") return unlendableDetail(result.reason)
    return result.resource.kind === "variable" ? variableRefused(result.reason ?? "") : ENDPOINT_KEPT
  }
  return OUTCOME_REFUSALS[code] ?? code
}

const SWITCH_REFUSED = "switch_refused"
const NODE_REFUSED = "node_refused"
export const NEW_ENTRY_REFUSED = "The node refused the new entry."
const NEW_ENTRY_MISSING = "The node did not get the new entry."
export const switchedFrom = (sibling: string) => `Switched from ${sibling}.`
export const keptSibling = (sibling: string, why: string) => `Kept ${sibling}: ${why}`

/** Why a switch left the node holding its old entry, from the code the new entry was refused with. */
function switchRefusal(code: string | undefined): string {
  if (code === undefined) return NEW_ENTRY_MISSING
  return code === NODE_REFUSED ? NEW_ENTRY_REFUSED : OUTCOME_REFUSALS[code] ?? code
}

/** What a switch did with `sibling`, the entry a node held before: took it off, or kept it and why. Null when the
 * node did not hold it. */
export function switchOutcome(sibling: string, removal: NodeOutcome): string | null {
  if (removal.outcome === "removed") return switchedFrom(sibling)
  if (removal.outcome !== "refused") return null
  return keptSibling(sibling, removal.code === SWITCH_REFUSED ? switchRefusal(removal.reason) : outcomeReason(removal) ?? OUTCOME_LABELS.refused)
}

/** What the hub says of a Copilot token its own GitHub sign-in did not get. */
const UNLENDABLE_TOKEN = "token_origin"
const KEPT_BECAUSE: Record<string, string> = {
  reference: "its name, base URL, or models read a variable or a file",
  invalid_base_url: "its base URL holds a user name, password, query, or fragment, or does not start with http or https",
}
export const lendingReason = (code: string) => KEPT_BECAUSE[code] ?? REFUSALS[code] ?? code
/** Why the hub cannot lend this account. */
export const unlendableDetail = (reason: string | undefined) =>
  reason === undefined || reason === UNLENDABLE_TOKEN
    ? NEVER_LENT_DETAIL
    : `This server keeps this provider's definition to itself, as ${lendingReason(reason)}. Change it in providers.toml to lend its accounts.`

export const BASE_URL_EMPTY = "Enter the address the provider's API answers at."
export const BASE_URL_SCHEME = "Use an http:// or https:// address."
export const BASE_URL_SECRET = "Leave the user name, password, query, and fragment out of the address. Give a key in the API key field."
const MAX_MODEL_COUNT = 32

/** Why `url` cannot be a custom provider's base URL, or null when it may be one. The hub checks it again. */
export function baseUrlProblem(url: string): string | null {
  const given = url.trim()
  if (given === "") return BASE_URL_EMPTY
  let parsed: URL
  try {
    parsed = new URL(given)
  } catch {
    return BASE_URL_SCHEME
  }
  if (parsed.protocol !== "https:" && parsed.protocol !== "http:") return BASE_URL_SCHEME
  if (parsed.username !== "" || parsed.password !== "" || parsed.search !== "" || parsed.hash !== "" || given.endsWith("?") || given.endsWith("#")) return BASE_URL_SECRET
  return null
}

/** The model names in `text`, split at commas, spaces, and line breaks. */
export function parsedModels(text: string): string[] {
  return [...new Set(text.split(/[\s,]+/).filter(Boolean))]
}

export const tooManyModels = (models: readonly string[]) => (models.length > MAX_MODEL_COUNT ? `Declare at most ${MAX_MODEL_COUNT} models, or none to ask the endpoint.` : null)

/** The choices whose name or slug holds every word of `query`, in the order the hub listed them. */
export function matchingChoices(choices: readonly LoginChoice[], query: string): LoginChoice[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean)
  return choices.filter((choice) => {
    const named = `${choice.name} ${choice.provider}`.toLowerCase()
    return words.every((word) => named.includes(word))
  })
}

export const ENTERPRISE_HOST_EMPTY = "Enter the host name, such as company or company.ghe.com."
export const ENTERPRISE_HOST_INSECURE = "Use https://, or the host name alone."
export const ENTERPRISE_HOST_MALFORMED = "Enter the host name alone, with no path, port, or spaces."
export const ENTERPRISE_HOST_PUBLIC = "github.com is public GitHub. Choose GitHub Copilot instead."
const HOST_NAME = /^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)*$/i
const PUBLIC_GITHUB = /^(.+\.)?github\.com$/i
const HTTPS_PREFIX = /^https:\/\//i
const HTTP_PREFIX = /^http:\/\//i

/** Why `host` is no GitHub Enterprise host name, or null when it may be one. The hub checks it again. */
export function enterpriseHostProblem(host: string): string | null {
  const given = host.trim()
  if (HTTP_PREFIX.test(given)) return ENTERPRISE_HOST_INSECURE
  const name = given.replace(HTTPS_PREFIX, "").replace(/\/$/, "")
  if (name === "") return ENTERPRISE_HOST_EMPTY
  if (!HOST_NAME.test(name)) return ENTERPRISE_HOST_MALFORMED
  if (PUBLIC_GITHUB.test(name)) return ENTERPRISE_HOST_PUBLIC
  return null
}

/** When a window of a reading resets, as the accounts list states it. */
export function resetsAt(window: QuotaReading["windows"][number]): string | null {
  return window.resets_at_ms === undefined ? null : new Date(window.resets_at_ms).toISOString()
}

export const noteText = (note: QuotaNote) => `${note.label} · ${note.detail}`

export function readingAgeOf(reading: Pick<QuotaReading, "observed_at_ms">, now = Date.now()): string {
  return readingAge(Math.max(0, (now - reading.observed_at_ms) / MS_PER_SECOND))
}

type HubRead = Extract<HubReading, { state: "read" }>
export type FreshestReading = { reader: "hub"; reading: HubRead } | { reader: "node"; reading: QuotaReading }

/** The newest reading of one account, from this server's own read or a borrowing node's. Every reading is of the same
 * account and comes whole from the provider, so the newest one stands for all of them. A tie goes to this server. */
export function freshestReading({ readings, hub_reading }: Pick<FleetHubProviderAccount, "readings" | "hub_reading">): FreshestReading | null {
  let freshest: FreshestReading | null = hub_reading?.state === "read" ? { reader: "hub", reading: hub_reading } : null
  for (const reading of readings) {
    if (!freshest || reading.observed_at_ms > freshest.reading.observed_at_ms) freshest = { reader: "node", reading }
  }
  return freshest
}

export function sharedWith(others: number): string | null {
  if (others === 0) return null
  return others === 1 ? "Also lent to 1 other node" : `Also lent to ${others} other nodes`
}

const OFF_CLASS_NOUNS: Record<ModelClass, string> = { decisions: "decision models", embeddings: "embedding models" }
/** Offers to put a lent model in use on the `nodes` it went to whose class of models is off. */
export const lentOfferLabel = (name: string, nodes: number, kind: ModelClass) =>
  `Use ${name} on ${nodes === 1 ? "1 node" : `${nodes} nodes`} where ${OFF_CLASS_NOUNS[kind]} are off`
export const PUTTING_IN_USE = "Putting it in use…"
export const LENT_IN_USE = "Now in use."
export const LENT_NOT_LISTED = "Offline, or it does not list the model yet."
export const OPEN_MODELS_TAB = "Open its Models tab"
