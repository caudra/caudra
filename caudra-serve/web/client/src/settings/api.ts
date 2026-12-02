import { z } from "zod"

import { signedIn } from "@/lib/api"
import { nodePrefix, type NodeId } from "@/lib/node"
import type { Fetch, TokenStorage } from "@/store/shell"

const CAPABILITIES_PATH = "/manage/capabilities"
const SCHEMA_PATH = "/manage/settings/schema"
const SETTINGS_PATH = "/manage/settings"
const JSON_TYPE = "application/json"
/** The operations a node lists once it serves its settings. */
export const READ_OPERATION = "settings.read"
export const WRITE_OPERATION = "settings.write"
/** The schema version this page reads. */
export const SCHEMA_VERSION = 1

export const capabilitiesPath = (node: NodeId) => `${nodePrefix(node)}${CAPABILITIES_PATH}`
export const schemaPath = (node: NodeId) => `${nodePrefix(node)}${SCHEMA_PATH}`
export const settingsPath = (node: NodeId, project?: string) =>
  `${nodePrefix(node)}${SETTINGS_PATH}${project === undefined ? "" : `?${new URLSearchParams({ project })}`}`

const capabilitiesSchema = z.object({ version: z.number(), operations: z.array(z.string()) })

/** A value as a key takes it. */
export const settingValueSchema = z.union([z.boolean(), z.number(), z.string(), z.array(z.string())])
export type SettingValue = z.infer<typeof settingValueSchema>

export const fieldKindSchema = z.enum(["bool", "integer", "float", "text", "choice", "list"])
export type FieldKind = z.infer<typeof fieldKindSchema>

/** When a change takes effect: at once, for new sessions, or after a restart. */
export const appliesSchema = z.enum(["now", "new_session", "restart"])
export type Applies = z.infer<typeof appliesSchema>

const fieldSchema = z.object({
  /** The dotted path an edit names the key by. */
  key: z.string(),
  name: z.string(),
  /** What the page calls the key. A node older than labels sends none, and the page shows `name`. */
  label: z.string().optional(),
  kind: fieldKindSchema,
  /** Null when only `default_text` states it, or the key is secret. */
  default: settingValueSchema.nullable(),
  default_text: z.string().nullable(),
  min: z.number().nullable(),
  max: z.number().nullable(),
  choices: z.array(z.string()),
  /** The environment variable that sets the key in a node's processes. */
  env: z.string().nullable(),
  /** Whether `env` wins over the files, else it only stands in for a key the global file leaves unset. */
  env_overrides: z.boolean(),
  description: z.string(),
  secret: z.boolean(),
  scope: z.enum(["global", "project", "both"]),
  applies: appliesSchema,
})

/** `title` and `summary` are missing from a node older than them. */
const tableSchema = z.object({ path: z.array(z.string()), docs: z.string(), title: z.string().optional(), summary: z.string().optional(), fields: z.array(fieldSchema) })
const sectionSchema = z.object({ id: z.string(), title: z.string(), tables: z.array(tableSchema) })
export const settingsSchemaSchema = z.object({ version: z.number(), sections: z.array(sectionSchema) })

/** What a file holds for a key: a value, a secret's reference as written, a secret that is set or a value of a
 * shape the key does not take, or a table key's TOML. */
export const storedSchema = z.discriminatedUnion("state", [
  z.object({ state: z.literal("value"), value: settingValueSchema }),
  z.object({ state: z.literal("reference"), reference: z.string() }),
  z.object({ state: z.literal("hidden") }),
  z.object({ state: z.literal("raw"), toml: z.string() }),
])

/** Where the value in force comes from. `cli` is for a value a process took from its command line. */
export const sourceSchema = z.enum(["default", "global", "project", "env", "cli"])

const envelopeSchema = z.object({
  stored: storedSchema.nullable(),
  effective: storedSchema.nullable(),
  source: sourceSchema,
  locked_by: z.string().nullable(),
  revision: z.string(),
  applies: appliesSchema,
  /** The key's variable is set in the node's process to text the process ignores. */
  env_invalid: z.boolean(),
  /** What the project asked about sets. */
  project: storedSchema.optional(),
})

export const settingsReplySchema = z.object({
  revision: z.string(),
  project: z.string().nullable(),
  settings: z.record(z.string(), envelopeSchema),
})

const writtenSchema = z.object({
  revision: z.string(),
  changed: z.array(z.object({ key: z.string(), applies: appliesSchema })),
})

/** Why one edit of a write did not fit, by its place in the list. */
export const problemSchema = z.object({ index: z.number(), key: z.string().nullable(), kind: z.string(), message: z.string() })
export const refusalSchema = z.object({ error: z.string(), kind: z.string(), errors: z.array(problemSchema).optional() })

export type SettingsSchema = z.infer<typeof settingsSchemaSchema>
export type SettingsSection = SettingsSchema["sections"][number]
export type SettingsTable = SettingsSection["tables"][number]
export type SettingField = SettingsTable["fields"][number]
export type Stored = z.infer<typeof storedSchema>
export type Source = z.infer<typeof sourceSchema>
export type Envelope = z.infer<typeof envelopeSchema>
export type SettingsReply = z.infer<typeof settingsReplySchema>
export type Written = z.infer<typeof writtenSchema>
export type Problem = z.infer<typeof problemSchema>

export type SettingEdit = { op: "set"; key: string; value: SettingValue } | { op: "unset"; key: string }

export interface SettingsClient {
  /** The management operations the node answers. */
  operations: (node: NodeId, signal?: AbortSignal) => Promise<string[]>
  schema: (node: NodeId, signal?: AbortSignal) => Promise<SettingsSchema>
  read: (node: NodeId, project?: string, signal?: AbortSignal) => Promise<SettingsReply>
  /** Writes every edit or none, while the node's file is still at `revision`. */
  write: (node: NodeId, revision: string, edits: SettingEdit[]) => Promise<Written>
}

export function settingsClient(fetch: Fetch, storage: TokenStorage): SettingsClient {
  const send = signedIn(fetch, storage)
  return {
    operations: async (node, signal) => capabilitiesSchema.parse(await (await send(capabilitiesPath(node), { signal })).json()).operations,
    schema: async (node, signal) => settingsSchemaSchema.parse(await (await send(schemaPath(node), { signal })).json()),
    read: async (node, project, signal) => settingsReplySchema.parse(await (await send(settingsPath(node, project), { signal })).json()),
    write: async (node, revision, edits) => {
      const written = await send(settingsPath(node), {
        method: "PATCH",
        headers: { "Content-Type": JSON_TYPE, "If-Match": `"${revision}"` },
        body: JSON.stringify({ edits }),
      })
      return writtenSchema.parse(await written.json())
    },
  }
}
