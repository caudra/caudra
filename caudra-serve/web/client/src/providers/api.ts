import { z } from "zod"

import { signedIn } from "@/lib/api"
import { nodePrefix, type NodeId } from "@/lib/node"
import type { Fetch, TokenStorage } from "@/store/shell"

export const READ_PROVIDERS = "providers.read"
export const WRITE_PROVIDERS = "providers.write"
export const HIDDEN_API_KEY = "<hidden>"
export const PROVIDER_SCHEMA_PATH = "/manage/provider-schema"
const strings = z.array(z.string())
const bound = z.number().int().nonnegative()
const reasoning = z.discriminatedUnion("type", [
  z.looseObject({ type: z.literal("toggle") }),
  z.looseObject({ type: z.literal("effort"), values: strings }),
  z.looseObject({ type: z.literal("budget_tokens"), min: bound.optional(), max: bound.optional() }),
])
export type Reasoning = z.infer<typeof reasoning>
const modelFields = z.looseObject({
  context_window: bound, max_output_tokens: bound, supports_tool_examples: z.boolean(), supports_thinking: z.boolean(), requires_thinking: z.boolean(),
  supports_vision: z.boolean(), supports_pdf: z.boolean(), supports_cache_breakpoints: z.boolean(), reasoning_options: z.array(reasoning),
  pricing_input: z.number(), pricing_output: z.number(), pricing_cache_write: z.number(), pricing_cache_read: z.number(), pricing_fast_input: z.number(), pricing_fast_output: z.number(),
}).partial()
const definition = z.looseObject({
  display_name: z.string().nullable(), protocol: z.enum(["openai", "openai-responses", "anthropic", "google"]).nullable(), base_url: z.string().nullable(),
  /** `NAME` while `api_key` is exactly `{env:NAME}`. Older nodes read their key from it. */
  api_key_env: z.string().nullable().optional(), default_model: z.string().nullable(), discover_models: z.boolean(),
  purposes: z.record(z.string(), z.union([z.string(), strings])), model_defaults: modelFields.nullable(), models: z.array(modelFields.extend({ id: z.string() })),
})
export const formBody = definition.partial().extend({ api_key: z.string().nullable().optional(), keep_credentials_for_new_origin: z.literal(true).optional() })
const entry = z.object({
  slug: z.string(), kind: z.enum(["custom", "builtin", "hub_defined"]), hub: z.string().nullable(), display_name: z.string(), written: z.boolean(),
  definition: definition.nullable(), references: strings, api_key: z.enum(["set", "unset", "reference"]),
  /** `api_key` as written when it holds no key to hide: one whole reference, or `""` for no key. Absent from older nodes. */
  api_key_text: z.string().nullable().optional(), toml: z.string().nullable(), problems: strings, saved_provider_accounts: z.boolean(),
  lent_to: strings.optional(),
})
const list = z.object({ revision: z.string(), providers: z.array(entry) })
const field = z.object({ name: z.string(), type: z.string(), default: z.string(), min: bound.nullable(), max: bound.nullable(), choices: strings, description: z.string(), secret: z.boolean(), applies_to: z.enum(["custom", "builtin", "both"]) })
const fields = z.array(field)
const schema = z.object({ provider: fields, purposes: fields, model: fields, model_entry: fields })
const saved = z.object({ revision: z.string(), created: z.boolean() })
const deleted = z.object({ revision: z.string(), provider_accounts_deleted: bound })
const renameWarning = z.union([
  z.object({ kind: z.literal("env_name"), from: z.string(), to: z.string(), set: z.boolean() }),
  z.object({ kind: z.literal("key_env_written"), name: z.string() }),
  z.object({ kind: z.literal("model_filter"), key: z.string(), pattern: z.string() }),
  z.object({ kind: z.literal("steering_kept"), key: z.string() }),
  z.object({ kind: z.literal("history_kept"), rows: bound }),
  z.looseObject({ kind: z.string() }),
])
const renamed = z.object({ revision: z.string(), slug: z.string(), warnings: z.array(renameWarning) })
export type RenameWarning = z.infer<typeof renameWarning>
export type Renamed = z.infer<typeof renamed>
export const KEY_FOR_OLD_ORIGIN = "key_for_old_origin"
export const refusal = z.object({ error: z.string(), kind: z.string(), code: z.string().optional(), nodes: strings.optional(), keys_elsewhere: z.boolean().optional() })
export type Provider = z.infer<typeof entry>
export type ProviderSchema = z.infer<typeof schema>
export type ProviderField = z.infer<typeof field>
export type FormBody = z.infer<typeof formBody>
export type Providers = z.infer<typeof list>

export function providersClient(fetch: Fetch, storage: TokenStorage) {
  const send = signedIn(fetch, storage)
  const path = (node: NodeId) => `${nodePrefix(node)}/manage/providers`
  const target = (node: NodeId, slug: string) => `${path(node)}/${encodeURIComponent(slug)}`
  const write = async (url: string, method: string, revision: string, body: unknown) => (await send(url, {
    method, headers: { "If-Match": `"${revision}"`, "Content-Type": "application/json" }, body: JSON.stringify(body),
  })).json()
  return {
    list: async (node: NodeId, signal?: AbortSignal) => list.parse(await (await send(path(node), { signal })).json()),
    schema: async (node: NodeId, signal?: AbortSignal) => schema.parse(await (await send(`${nodePrefix(node)}${PROVIDER_SCHEMA_PATH}`, { signal })).json()),
    save: async (node: NodeId, slug: string, revision: string, body: FormBody) => saved.parse(await write(target(node, slug), "PUT", revision, formBody.parse(body))),
    toml: async (node: NodeId, slug: string, revision: string, toml: string, keepCredentials: boolean) => saved.parse(await write(`${target(node, slug)}/toml`, "PUT", revision, { toml, ...(keepCredentials ? { keep_credentials_for_new_origin: true } : {}) })),
    remove: async (node: NodeId, slug: string, revision: string, deleteProviderAccounts: boolean) => deleted.parse(await write(target(node, slug), "DELETE", revision, { delete_provider_accounts: deleteProviderAccounts })),
    rename: async (node: NodeId, slug: string, revision: string, to: string) => renamed.parse(await write(`${target(node, slug)}/rename`, "POST", revision, { to })),
  }
}
