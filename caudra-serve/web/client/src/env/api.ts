import { z } from "zod"

import { outcomeSchema, type NodeOutcome } from "@/hub-provider-accounts/api"
import { signedIn } from "@/lib/api"
import { nodePrefix, type NodeId } from "@/lib/node"
import type { SpaceId } from "@/spaces/api"
import type { Fetch, TokenStorage } from "@/store/shell"

const JSON_TYPE = "application/json"
const ENV_PATH = "/manage/env"
export const HUB_ENV_PATH = "/api/hub-env"
export const HUB_ENV_ENTRIES_PATH = `${HUB_ENV_PATH}/entries`
export const HUB_ENV_REVEAL_PATH = `${HUB_ENV_PATH}/reveal`
export const HUB_ENV_KEEP_PATH = `${HUB_ENV_PATH}/keep`
/** The operations a node lists for what this page may do with its environment. */
export const ENV_READ_OPERATION = "env.read"
export const ENV_WRITE_OPERATION = "env.write"
export const ENV_REVEAL_OPERATION = "env.reveal"

export const envPath = (node: NodeId) => `${nodePrefix(node)}${ENV_PATH}`
export const envRevealPath = (node: NodeId) => `${envPath(node)}/reveal`
const envSecretsPath = (node: NodeId) => `${envPath(node)}/secrets`
export const hubEntryPath = (id: string) => `${HUB_ENV_ENTRIES_PATH}/${encodeURIComponent(id)}`
export const hubUsesPath = (name: string) => `${HUB_ENV_PATH}/hub-uses/${encodeURIComponent(name)}`

export const lentKindSchema = z.enum(["variable", "secret"])
export type LentKind = z.infer<typeof lentKindSchema>

const lentEntrySchema = z.object({ name: z.string(), id: z.string(), label: z.string(), kind: lentKindSchema })

/** What the hub's own choice does to one of its config's names: another entry replaces it, or none is used. */
const hubUseSchema = z.discriminatedUnion("state", [
  z.object({ state: z.literal("replaced"), entry: lentEntrySchema }),
  z.object({ state: z.literal("skipped") }),
])
export type HubUse = z.infer<typeof hubUseSchema>

/** A `set` value as written: a literal the node never shows unasked, the reference text it reads, or a mix of both that
 * it never shows. */
const setValueSchema = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("literal") }),
  z.object({ kind: z.literal("reference"), reference: z.string() }),
  z.object({ kind: z.literal("masked") }),
])

const setRowSchema = z.object({ name: z.string(), value: setValueSchema, hub: hubUseSchema.nullish() })
export type SetRow = z.infer<typeof setRowSchema>

const passRowSchema = z.object({
  pattern: z.string(),
  matches: z.discriminatedUnion("state", [
    z.object({ state: z.literal("present") }),
    z.object({ state: z.literal("absent") }),
    z.object({ state: z.literal("names"), names: z.number() }),
    z.object({ state: z.literal("invalid") }),
  ]),
})
export type PassRow = z.infer<typeof passRowSchema>

/** Only an older node, which reads the `.env` file of a project too, names `project_env_file`. */
const envSourceSchema = z.enum(["process", "global_env_file", "project_env_file"])
export type EnvSource = z.infer<typeof envSourceSchema>

/** Whether a host variable reaches shell commands, and why. `prefix` names the `pass` pattern that forwards it. */
const forwardingSchema = z.discriminatedUnion("state", [
  z.object({ state: z.literal("built_in") }),
  z.object({ state: z.literal("host_pane") }),
  z.object({ state: z.literal("prefix"), detail: z.string() }),
  z.object({ state: z.literal("listed") }),
  z.object({ state: z.literal("not_forwarded") }),
  z.object({ state: z.literal("unforwardable"), detail: z.string() }),
])
export type Forwarding = z.infer<typeof forwardingSchema>

/** A variable of the node's own environment, by name only. */
const hostRowSchema = z.object({ name: z.string(), source: envSourceSchema, forwarding: forwardingSchema })
export type HostRow = z.infer<typeof hostRowSchema>

const rememberedSchema = z.object({ name: z.string(), hub: hubUseSchema.nullish() })
/** A saved secret of a space other than General. `path` names that space where this browser does not know it. */
const spaceSecretSchema = z.object({ name: z.string(), space: z.string(), path: z.string() })
const sessionSecretSchema = z.object({ name: z.string(), session_id: z.string(), title: z.string().nullish(), expires_at_ms: z.number(), expired: z.boolean() })

/** How a variable the hub lends fares on the node: in use, beaten by the node's own value, waiting for the link, or
 * refused with the node's code. */
const lentStatusSchema = z.discriminatedUnion("state", [
  z.object({ state: z.literal("active") }),
  z.object({ state: z.literal("overridden"), detail: z.enum(["forwarded", "set", "secret"]) }),
  z.object({ state: z.literal("unavailable") }),
  z.object({ state: z.literal("refused"), detail: z.string() }),
])
export type LentStatus = z.infer<typeof lentStatusSchema>

const lentRowSchema = lentEntrySchema.extend({ status: lentStatusSchema })
export type LentRow = z.infer<typeof lentRowSchema>

/** A node's shell environment by name. No value appears in it, only reference text. */
const envReplySchema = z.object({
  revision: z.string(),
  set: z.array(setRowSchema),
  pass: z.array(passRowSchema),
  host: z.array(hostRowSchema),
  remembered: z.array(rememberedSchema),
  space_secrets: z.array(spaceSecretSchema).default([]),
  session_secrets: z.array(sessionSecretSchema),
  lent: z.array(lentRowSchema),
})
export type EnvReply = z.infer<typeof envReplySchema>

/** One change of the node's `[agent.shell_env]`. */
export type EnvOp =
  | { op: "set"; name: string; value: string }
  | { op: "unset"; name: string }
  | { op: "pass_add"; pattern: string }
  | { op: "pass_remove"; pattern: string }
  | { op: "forward"; name: string }
  | { op: "unforward"; name: string }

/** Where a secret lives: every session of General, every session of another space, or one session's tree. */
export type SecretScope = "remembered" | { space: SpaceId } | { session: string }

const revisionSchema = z.object({ revision: z.string() })
const revealedSchema = z.object({ value: z.string() })

const nodeRefusalSchema = z.object({ node: z.string(), code: z.string() })

/** One lendable entry, never with its value: a reference shows as its text, anything else as `masked`. */
const hubEntrySchema = z.object({
  id: z.string(),
  name: z.string(),
  label: z.string(),
  kind: lentKindSchema,
  masked: z.boolean(),
  reference: z.string().optional(),
  /** The hub's own `set` entry or remembered secret, which only its own environment changes. */
  config_backed: z.boolean(),
  updated_at: z.number().optional(),
  holders: z.array(z.string()),
  used_on_hub: z.boolean(),
  refusals: z.array(nodeRefusalSchema).default([]),
})
export type HubEntry = z.infer<typeof hubEntrySchema>

const hubNameSchema = z.object({ name: z.string(), entries: z.array(hubEntrySchema), skipped_on_hub: z.boolean() })
export type HubName = z.infer<typeof hubNameSchema>

const hubEnvReplySchema = z.object({
  revision: z.string(),
  names: z.array(hubNameSchema),
  pass: z.array(z.object({ pattern: z.string(), unlendable: z.string() })),
})
export type HubEnvReply = z.infer<typeof hubEnvReplySchema>

const entryReplySchema = revisionSchema.extend({ entry: hubEntrySchema })
/** A new entry, with what lending it did for each node `lend_to` named. */
const createdReplySchema = entryReplySchema.extend({ lent: z.array(outcomeSchema).default([]) })
/** A kept secret: the entry the node holds it by, and the digest the node holds the value by once it arrives. */
const keptReplySchema = createdReplySchema.extend({ digest: z.string() })
export type KeptReply = z.infer<typeof keptReplySchema>

/** Why the hub kept nothing: the node's entry of the name, or its holders, are not what the keep confirmed, or the
 * node did not take the new entry. */
export const keepRefusalSchema = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("holders_changed"), held: z.string().nullable(), holders: z.array(z.string()) }),
  z.object({ kind: z.literal("not_kept"), lent: z.array(outcomeSchema) }),
])

export interface NewEntry {
  name: string
  label: string
  kind: LentKind
  value: string
  use_on_hub: boolean
  /** The nodes the hub lends the new entry to at once. */
  lend_to?: NodeId[]
}

export interface CreatedEntry {
  entry: HubEntry
  lent: NodeOutcome[]
}

export interface EntryChange {
  name?: string
  label?: string
  value?: string
}

/** A secret a session on `node` asked for, kept on the hub for that node. `replace` names the entry of `name` the
 * node holds and every holder the user confirmed. `label` names the new entry when the hub creates one. */
export interface KeptSecret {
  node: NodeId
  name: string
  value: string
  label?: string
  replace?: { id: string; holders: string[] }
}

export interface EnvClient {
  read: (node: NodeId, signal?: AbortSignal) => Promise<EnvReply>
  /** Applies `ops` in one save while the node's environment is still at `revision`, answering the next revision. */
  edit: (node: NodeId, revision: string, ops: EnvOp[]) => Promise<string>
  /** A literal `set` value, which the node answers for no other kind. */
  reveal: (node: NodeId, name: string) => Promise<string>
  /** Saves or replaces a secret. `replace` consents to replacing a `set` entry of the same name. */
  saveSecret: (node: NodeId, revision: string, name: string, value: string, scope: SecretScope, replace: boolean) => Promise<string>
  deleteSecret: (node: NodeId, revision: string, name: string, scope: SecretScope) => Promise<string>
  /** Makes a session's secret one every session gets. */
  moveSecret: (node: NodeId, revision: string, name: string, session: string, replace: boolean) => Promise<string>
  renewSecret: (node: NodeId, name: string, session: string) => Promise<string>
  hub: (signal?: AbortSignal) => Promise<HubEnvReply>
  createEntry: (revision: string, entry: NewEntry) => Promise<CreatedEntry>
  changeEntry: (revision: string, id: string, change: EntryChange) => Promise<HubEntry>
  removeEntry: (revision: string, id: string) => Promise<void>
  /** A literal variable entry's value, which the hub answers for no other kind. */
  revealEntry: (id: string) => Promise<string>
  /** Makes `entry` the one this hub's own shell commands use for `name`, or none with null. */
  useOnHub: (revision: string, name: string, entry: string | null) => Promise<void>
  /** Keeps a secret on the hub for a node: over the secret entry of its name the node holds, else in a new entry
   * the node switches to. */
  keep: (secret: KeptSecret) => Promise<KeptReply>
}

export function envClient(fetch: Fetch, storage: TokenStorage): EnvClient {
  const send = signedIn(fetch, storage)
  const json = async (path: string, method: string, body: unknown, revision?: string): Promise<unknown> => {
    const headers: Record<string, string> = { "Content-Type": JSON_TYPE }
    if (revision !== undefined) headers["If-Match"] = `"${revision}"`
    return (await send(path, { method, headers, body: JSON.stringify(body) })).json()
  }
  const written = async (path: string, method: string, body: unknown, revision?: string) => revisionSchema.parse(await json(path, method, body, revision)).revision
  const secrets = (node: NodeId, action = "") => `${envSecretsPath(node)}${action}`
  return {
    read: async (node, signal) => envReplySchema.parse(await (await send(envPath(node), { signal })).json()),
    edit: (node, revision, ops) => written(envPath(node), "PATCH", { ops }, revision),
    reveal: async (node, name) => revealedSchema.parse(await json(envRevealPath(node), "POST", { name })).value,
    saveSecret: (node, revision, name, value, scope, replace) => written(secrets(node), "POST", { name, value, scope, replace }, revision),
    deleteSecret: (node, revision, name, scope) => written(secrets(node), "DELETE", { name, scope }, revision),
    moveSecret: (node, revision, name, session, replace) => written(secrets(node, "/move"), "POST", { name, scope: { session }, replace }, revision),
    renewSecret: (node, name, session) => written(secrets(node, "/renew"), "POST", { name, scope: { session } }),
    hub: async (signal) => hubEnvReplySchema.parse(await (await send(HUB_ENV_PATH, { signal })).json()),
    createEntry: async (revision, entry) => createdReplySchema.parse(await json(HUB_ENV_ENTRIES_PATH, "POST", entry, revision)),
    changeEntry: async (revision, id, change) => entryReplySchema.parse(await json(hubEntryPath(id), "PATCH", change, revision)).entry,
    removeEntry: async (revision, id) => { await send(hubEntryPath(id), { method: "DELETE", headers: { "If-Match": `"${revision}"` } }) },
    revealEntry: async (id) => revealedSchema.parse(await json(HUB_ENV_REVEAL_PATH, "POST", { id })).value,
    useOnHub: async (revision, name, entry) => { await json(hubUsesPath(name), "PUT", { entry }, revision) },
    keep: async (secret) => keptReplySchema.parse(await json(HUB_ENV_KEEP_PATH, "POST", secret)),
  }
}
