import { z } from "zod"

import { Refused, signedIn } from "@/lib/api"
import { nodePrefix, SELF_NODE, type NodeId } from "@/lib/node"
import { MODEL_CLASSES, type ModelClass } from "@/models/api"
import type { Fetch, TokenStorage } from "@/store/shell"

const JSON_TYPE = "application/json"
export const loginsPath = (node: NodeId = SELF_NODE) => `${nodePrefix(node)}/manage/logins`
export const LOGINS_PATH = loginsPath()
const NOTICE_STATUS = 409
export const FLEET_HUB_PROVIDER_ACCOUNTS_PATH = "/api/hub-provider-accounts"
export const FLEET_REFRESH_PATH = "/api/hub-provider-accounts/refresh"
export const HUB_PROVIDERS_PATH = "/api/hub-provider-accounts/providers"

export const FLEET_HUB_MODELS_PATH = "/api/hub-models"
export const HUB_ASSIGNMENTS_PATH = "/api/hub-assignments"

export const hubProviderAccountsPath = (node: NodeId) => `/api/nodes/${node}/hub-provider-accounts`
export const hubModelsPath = (node: NodeId) => `/api/nodes/${node}/hub-models`
export const loginChoicesPath = (node?: NodeId) => `${loginsPath(node)}/choices`
export const LOGIN_CHOICES_PATH = loginChoicesPath()
export const loginPath = (id: string, node?: NodeId) => `${loginsPath(node)}/${id}`
export const loginFinishPath = (id: string, node?: NodeId) => `${loginPath(id, node)}/finish`

/** `keyless`: one of the hub's custom providers that takes no key, which a node uses with no lease. */
const kindSchema = z.enum(["subscription", "api_key", "keyless"])

const windowSchema = z.object({
  config_name: z.string().nullish(),
  model_scope: z.string().nullish(),
  label: z.string(),
  used_percent: z.number(),
  /** Unix milliseconds. */
  resets_at_ms: z.number().optional(),
})

/** One node's latest reading of a hub account's quota. Readings from different nodes are never added up. */
const readingSchema = z.object({
  node: z.string(),
  /** Unix milliseconds. */
  observed_at_ms: z.number(),
  windows: z.array(windowSchema),
})

/** A line of the hub's own reading that is no refilling window, such as a credit balance. */
const noteSchema = z.object({ label: z.string(), detail: z.string() })

/** The hub's own share-left thresholds for the provider, which colour a reading's bars. */
const thresholds = { switch_below: z.number(), prefer_below: z.number(), windows: z.array(z.string()).nullish() }

/** What the hub read itself of a subscription it stores. `reading` while a read is under way. */
const hubReadingSchema = z.discriminatedUnion("state", [
  z.object({ state: z.literal("not_read"), reading: z.boolean() }),
  z.object({ state: z.literal("read"), reading: z.boolean(), observed_at_ms: z.number(), stale: z.boolean(), windows: z.array(windowSchema), notes: z.array(noteSchema).optional() }),
  z.object({ state: z.literal("unsupported"), reading: z.boolean() }),
  z.object({
    state: z.literal("failed"),
    reading: z.boolean(),
    reason: z.string(),
    /** Signing in to the account again is what mends it. Absent on a hub older than signing in again from its page. */
    sign_in_refused: z.boolean().optional(),
  }),
])

const listedSchema = z.object({
  provider: z.string(),
  /** The name the hub shows the provider by. */
  provider_name: z.string(),
  provider_account: z.string(),
  kind: kindSchema,
  /** Whether the hub may lend it at all: a Copilot account only once the hub signed in with GitHub itself. */
  leasable: z.boolean(),
  /** Why the hub may not lend it: `token_origin` for a Copilot token, or why a custom provider's definition stays on the hub. */
  unlendable: z.string().optional(),
  /** The node may use it. */
  assigned: z.boolean(),
  /** How many other nodes may use it. */
  shared_with: z.number(),
  usage: readingSchema.optional(),
  ...thresholds,
  /** Where one of the hub's custom providers sends its requests. */
  base_url: z.string().optional(),
  /** The provider's notice, while the node uses this consumer subscription and another machine signs in with it too. */
  warning: z.string().optional(),
})

/** A custom provider of the hub's that the node refused, and the code that says why. */
const refusedSchema = z.object({ slug: z.string(), code: z.string() })

export const hubProviderAccountsReplySchema = z.object({
  revision: z.string(),
  /** Whether this hub manages the node, without which it lends it nothing. */
  managed: z.boolean(),
  provider_accounts: z.array(listedSchema),
  /** The hub's custom providers the node last refused. */
  refused: z.array(refusedSchema).optional(),
})

const fleetProviderAccountSchema = z.object({
  provider: z.string(),
  provider_name: z.string(),
  provider_account: z.string(),
  kind: kindSchema,
  leasable: z.boolean(),
  unlendable: z.string().optional(),
  /** The hub's own sessions never use it. Absent on a hub older than lend-only accounts. */
  lend_only: z.boolean().optional(),
  nodes: z.array(z.string()),
  readings: z.array(readingSchema),
  hub_reading: hubReadingSchema.optional(),
  ...thresholds,
  base_url: z.string().optional(),
  /** The provider's notice, shown before this consumer subscription is lent to more than one node. */
  sharing_warning: z.string().optional(),
})

export const fleetReplySchema = z.object({
  provider_accounts: z.array(fleetProviderAccountSchema),
  /** The hub is reading its subscriptions' quota, from before it lists them until the last provider answers. */
  refreshing: z.boolean(),
})

/** One of the hub's own decision or embedding endpoints, as its providers.toml writes it. */
const hubEndpointSchema = z.object({
  class: z.enum(MODEL_CLASSES),
  name: z.string(),
  protocol: z.string(),
  model: z.string(),
  /** Where it sends, only while it may leave the hub. */
  base_url: z.string().optional(),
  keyed: z.boolean(),
  /** Whether the hub may lend it at all. */
  lendable: z.boolean(),
  /** The code that keeps it on the hub, and what the hub says of it. */
  unlendable: z.string().optional(),
  reason: z.string().optional(),
})

export const fleetModelsReplySchema = z.object({ endpoints: z.array(hubEndpointSchema.extend({ nodes: z.array(z.string()) })) })

/** One of the hub's endpoints the node refused, and the code that says why. */
const refusedEndpointSchema = z.object({ class: z.enum(MODEL_CLASSES), name: z.string(), code: z.string() })

export const hubModelsReplySchema = z.object({
  revision: z.string(),
  managed: z.boolean(),
  /** `assigned_keyless`: the node was given it without its key, which a save sends back unchanged until the key is chosen too. */
  endpoints: z.array(hubEndpointSchema.extend({ assigned: z.boolean(), assigned_keyless: z.boolean().optional() })),
  refused: z.array(refusedEndpointSchema).optional(),
})

const providerAccountResourceSchema = z.object({ provider: z.string(), provider_account: z.string(), keyless: z.boolean().optional() })
const endpointResourceSchema = z.object({ class: z.enum(MODEL_CLASSES), name: z.string(), keyless: z.boolean().optional() })
/** One of the hub's remote MCP servers. `keyless` lends one that signs in with nothing, so a sign-in the hub adds
 * later is lent only once it is given again. */
const mcpResourceSchema = z.object({ name: z.string(), keyless: z.boolean().optional() })
/** One of the hub's lendable env entries, by id. A node holds at most one entry of each variable name. */
const variableResourceSchema = z.object({ id: z.string() })
/** One of the hub library's entries or firewall profiles, by id, which the hub itself may hold too, as `self`. */
const libraryResourceSchema = z.object({ id: z.string() })

/** One of the hub's accounts or model endpoints, as a bulk change names it. `keyless` is explicit, so adding a
 * resource never turns a node's keyless assignment into a keyed one. */
const resourceSchema = z.discriminatedUnion("kind", [
  providerAccountResourceSchema.extend({ kind: z.literal("provider_account") }),
  endpointResourceSchema.extend({ kind: z.literal("endpoint") }),
  mcpResourceSchema.extend({ kind: z.literal("mcp") }),
  variableResourceSchema.extend({ kind: z.literal("variable") }),
  libraryResourceSchema.extend({ kind: z.literal("skill") }),
  libraryResourceSchema.extend({ kind: z.literal("profile") }),
  libraryResourceSchema.extend({ kind: z.literal("command") }),
  libraryResourceSchema.extend({ kind: z.literal("firewall_profile") }),
])
const LIBRARY_RESOURCE_KINDS: ReadonlySet<string> = new Set(["skill", "profile", "command"])
/** The id of `resource` when it is a hub library entry. */
export const libraryResourceId = (resource: HubResource) => (LIBRARY_RESOURCE_KINDS.has(resource.kind) ? (resource as { id: string }).id : undefined)

/** One paired node, whether this hub manages it, and what it holds. */
const holdingSchema = z.object({
  node: z.string(),
  label: z.string(),
  managed: z.boolean(),
  provider_accounts: z.array(providerAccountResourceSchema),
  endpoints: z.array(endpointResourceSchema),
  mcp: z.array(mcpResourceSchema).optional(),
  refused: z.array(refusedSchema).optional(),
  refused_endpoints: z.array(refusedEndpointSchema).optional(),
  refused_mcp: z.array(z.object({ name: z.string(), code: z.string() })).optional(),
  /** The ids of the hub's env entries it holds. */
  variables: z.array(z.string()).optional(),
  refused_variables: z.array(z.object({ id: z.string(), code: z.string() })).optional(),
  /** The ids of the hub library's entries it holds. */
  library: z.array(z.string()).optional(),
  /** The ids of the hub's firewall profiles it was given. */
  firewall_profiles: z.array(z.string()).optional(),
})

/** What a bulk change did for one node. `code` says why it was refused, and `reason` the code under it. */
export const outcomeSchema = z.object({
  resource: resourceSchema,
  node: z.string(),
  /** `conflict`: the node holds another entry of the variable's name, named in `held`. */
  outcome: z.enum(["assigned", "already_assigned", "removed", "not_assigned", "refused", "conflict"]),
  /** Whether the node holds it, or held it, without its key, which can differ from what was asked. */
  keyless: z.boolean().optional(),
  code: z.string().optional(),
  reason: z.string().optional(),
  held: z.object({ id: z.string(), label: z.string() }).optional(),
})

export const assignmentsReplySchema = z.object({
  revision: z.string(),
  nodes: z.array(holdingSchema),
  /** The ids of the hub library's entries the hub holds itself. */
  hub_library: z.array(z.string()).optional(),
  /** The ids of the hub's firewall profiles the hub was given itself. */
  hub_firewall_profiles: z.array(z.string()).optional(),
  results: z.array(outcomeSchema).optional(),
  /** Each library entry a change gave to holders that keep their own of its kind and name. */
  same_name_on_node: z.array(z.object({ id: z.string(), kind: z.string(), name: z.string(), nodes: z.array(z.string()) })).optional(),
})

const challengeSchema = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("device_code"), verification_uri: z.string(), user_code: z.string() }),
  z.object({ kind: z.literal("paste"), authorize_url: z.string() }),
  z.object({ kind: z.literal("api_key"), env_hint: z.string() }),
])

const methodSchema = z.enum(["subscription", "device", "browser", "api_key"])

/** A provider the hub may sign in to, built-in ones first, and the ways each offers. */
const choiceSchema = z.object({
  provider: z.string(),
  name: z.string(),
  source: z.enum(["built_in", "custom", "catalog"]),
  methods: z.array(methodSchema),
  /** The provider runs without a key, so a key is optional. */
  key_optional: z.boolean(),
  /** A login names the GitHub Enterprise host it signs in at. */
  needs_host: z.boolean(),
})

export const loginChoicesSchema = z.object({ providers: z.array(choiceSchema) })

const addedSchema = z.object({ provider: z.string() })

export const loginSchema = z.object({
  id: z.string(),
  provider: z.string(),
  state: z.enum(["pending", "in_progress", "done", "cancelled", "expired", "failed"]),
  challenge: challengeSchema,
  /** The account the login saved, once done. */
  provider_account: z.string().optional(),
  /** Why the last answer did not complete it. */
  problem: z.object({ kind: z.string(), error: z.string() }).optional(),
})

export type HubProviderAccountKind = z.infer<typeof kindSchema>
export type QuotaReading = z.infer<typeof readingSchema>
export type HubReading = z.infer<typeof hubReadingSchema>
export type QuotaNote = z.infer<typeof noteSchema>
export type ListedHubProviderAccount = z.infer<typeof listedSchema>
export type HubProviderAccountsReply = z.infer<typeof hubProviderAccountsReplySchema>
export type FleetHubProviderAccount = z.infer<typeof fleetProviderAccountSchema>
export type FleetReply = z.infer<typeof fleetReplySchema>
export type Login = z.infer<typeof loginSchema>
export type LoginMethod = z.infer<typeof methodSchema>
export type LoginChoice = z.infer<typeof choiceSchema>
/** `keyless` assigns a custom provider's definition alone, which a key stored later under the same name never replaces. */
export interface Assignment {
  provider: string
  provider_account: string
  keyless?: true
}
/** A saved account to sign in to again, on the machine that stores it. */
export interface StoredAccount {
  node: NodeId
  provider: string
  account: string
}
export interface LoginOptions {
  /** The GitHub Enterprise host a `copilot-enterprise` login signs in at. */
  host?: string
  /** The machine that signs in and saves the account, the hub's own by default. */
  node?: NodeId
  /** The saved account the login replaces, instead of adding one. */
  account?: string
}
export type LoginAnswer = { pasted: string } | { api_key: string }
export type RefusedProvider = z.infer<typeof refusedSchema>
export type FleetHubEndpoint = z.infer<typeof fleetModelsReplySchema>["endpoints"][number]
export type HubModelsReply = z.infer<typeof hubModelsReplySchema>
export type ListedHubEndpoint = HubModelsReply["endpoints"][number]
export type RefusedEndpoint = z.infer<typeof refusedEndpointSchema>
/** `keyless` lends an endpoint the hub keeps no key for, which a key saved later never joins. */
export interface EndpointAssignment {
  class: ModelClass
  name: string
  keyless?: true
}
export type HubResource = z.infer<typeof resourceSchema>
export type NodeHolding = z.infer<typeof holdingSchema>
export type NodeOutcome = z.infer<typeof outcomeSchema>
export type AssignmentsReply = z.infer<typeof assignmentsReplySchema>
/** Which nodes a bulk change reaches: one node by id. */
export interface HubTarget {
  node: string
}
export interface AssignmentChange {
  resource: HubResource
  add: HubTarget[]
  remove: HubTarget[]
}
/** A custom provider to add to the hub. With no `models`, nodes ask the endpoint. `keyed` when a key follows. */
export interface NewProvider {
  name: string
  protocol: string
  base_url: string
  models: string[]
  keyed: boolean
}

export interface HubProviderAccountsClient {
  fleet: (signal?: AbortSignal) => Promise<FleetReply>
  /** Asks the hub to read every subscription it stores. It answers before the providers do. */
  refreshFleet: () => Promise<void>
  read: (node: NodeId, signal?: AbortSignal) => Promise<HubProviderAccountsReply>
  /** Replaces the accounts `node` may use, while the hub's list is still at `revision`. */
  write: (node: NodeId, revision: string, assigned: Assignment[]) => Promise<HubProviderAccountsReply>
  choices: (signal?: AbortSignal, node?: NodeId) => Promise<LoginChoice[]>
  begin: (provider: string, method: LoginMethod, noticeAccepted: boolean, options?: LoginOptions) => Promise<Login>
  login: (id: string, node?: NodeId) => Promise<Login>
  finish: (id: string, answer: LoginAnswer, node?: NodeId) => Promise<Login>
  cancel: (id: string, node?: NodeId) => Promise<void>
  /** Saves a custom provider in the hub's providers.toml and answers its slug. */
  addProvider: (provider: NewProvider) => Promise<string>
  fleetModels: (signal?: AbortSignal) => Promise<FleetHubEndpoint[]>
  readModels: (node: NodeId, signal?: AbortSignal) => Promise<HubModelsReply>
  /** Replaces the endpoints `node` may use, while the hub's list is still at `revision`. */
  writeModels: (node: NodeId, revision: string, assigned: EndpointAssignment[]) => Promise<HubModelsReply>
  /** Every paired node and what it holds of the hub's. */
  assignments: (signal?: AbortSignal) => Promise<AssignmentsReply>
  /** Applies `changes` in one save while the hub's assignments are still at `revision`, or nothing at all. */
  changeAssignments: (revision: string, changes: AssignmentChange[]) => Promise<AssignmentsReply>
}

export function hubProviderAccountsClient(fetch: Fetch, storage: TokenStorage): HubProviderAccountsClient {
  const send = signedIn(fetch, storage)
  const post = (path: string, body: unknown) => send(path, { method: "POST", headers: { "Content-Type": JSON_TYPE }, body: JSON.stringify(body) })
  const replace = async (path: string, revision: string, assigned: unknown[]) =>
    (await send(path, { method: "PUT", headers: { "Content-Type": JSON_TYPE, "If-Match": `"${revision}"` }, body: JSON.stringify({ assigned }) })).json()
  return {
    fleet: async (signal) => fleetReplySchema.parse(await (await send(FLEET_HUB_PROVIDER_ACCOUNTS_PATH, { signal })).json()),
    refreshFleet: async () => { await send(FLEET_REFRESH_PATH, { method: "POST" }) },
    read: async (node, signal) => hubProviderAccountsReplySchema.parse(await (await send(hubProviderAccountsPath(node), { signal })).json()),
    write: async (node, revision, assigned) => hubProviderAccountsReplySchema.parse(await replace(hubProviderAccountsPath(node), revision, assigned)),
    fleetModels: async (signal) => fleetModelsReplySchema.parse(await (await send(FLEET_HUB_MODELS_PATH, { signal })).json()).endpoints,
    readModels: async (node, signal) => hubModelsReplySchema.parse(await (await send(hubModelsPath(node), { signal })).json()),
    writeModels: async (node, revision, assigned) => hubModelsReplySchema.parse(await replace(hubModelsPath(node), revision, assigned)),
    assignments: async (signal) => assignmentsReplySchema.parse(await (await send(HUB_ASSIGNMENTS_PATH, { signal })).json()),
    changeAssignments: async (revision, changes) =>
      assignmentsReplySchema.parse(await (await send(HUB_ASSIGNMENTS_PATH, { method: "POST", headers: { "Content-Type": JSON_TYPE, "If-Match": `"${revision}"` }, body: JSON.stringify({ changes }) })).json()),
    choices: async (signal, node) => loginChoicesSchema.parse(await (await send(loginChoicesPath(node), { signal })).json()).providers,
    begin: async (provider, method, noticeAccepted, { host, node, account } = {}) =>
      loginSchema.parse(await (await post(loginsPath(node), { provider, method, notice_accepted: noticeAccepted, host, provider_account: account })).json()),
    login: async (id, node) => loginSchema.parse(await (await send(loginPath(id, node))).json()),
    finish: async (id, answer, node) => loginSchema.parse(await (await post(loginFinishPath(id, node), answer)).json()),
    cancel: async (id, node) => { await send(loginPath(id, node), { method: "DELETE" }) },
    addProvider: async (provider) => addedSchema.parse(await (await post(HUB_PROVIDERS_PATH, provider)).json()).provider,
  }
}

/** The provider's notice a login was refused for, until the user accepts it. */
export function noticeOf(error: unknown): string | null {
  if (!(error instanceof Refused) || error.status !== NOTICE_STATUS) return null
  const notice = (error.details as { notice?: unknown } | undefined)?.notice
  return typeof notice === "string" ? notice : null
}
