import { z } from "zod"

import { signedIn } from "@/lib/api"
import { nodePrefix, type NodeId } from "@/lib/node"
import { appliesSchema } from "@/settings/api"
import type { Fetch, TokenStorage } from "@/store/shell"

const MODELS_PATH = "/manage/models"
const JSON_TYPE = "application/json"
/** The operations a node lists for what this page may do with its models. */
export const MODELS_READ_OPERATION = "models.read"
export const MODELS_WRITE_OPERATION = "models.write"
export const MODELS_TEST_OPERATION = "models.test"
export const MODEL_CLASSES = ["decisions", "embeddings"] as const
export type ModelClass = (typeof MODEL_CLASSES)[number]

export const modelsPath = (node: NodeId) => `${nodePrefix(node)}${MODELS_PATH}`
export const endpointPath = (node: NodeId, kind: ModelClass, name: string) => `${modelsPath(node)}/${kind}/${encodeURIComponent(name)}`
export const classPath = (node: NodeId, kind: ModelClass) => `${modelsPath(node)}/${kind}`
export const testPath = (node: NodeId, kind: ModelClass, name: string) => `${endpointPath(node, kind, name)}/test`

/** `hub`: the hub leases the key, which the node holds in memory only. */
export const keyStateSchema = z.enum(["stored", "env", "hub", "none"])
export type KeyState = z.infer<typeof keyStateSchema>

export const endpointSchema = z.object({
  name: z.string(),
  protocol: z.string(),
  /** Null when it could carry a secret, such as a password or a token in its query, so the form asks for it again. */
  base_url: z.string().nullable(),
  model: z.string(),
  dimensions: z.number().nullable(),
  key: keyStateSchema,
  allow_http: z.boolean(),
  /** The preset whose server it calls, null for one of its own. */
  preset: z.string().nullable(),
  /** Whether the node defines it itself or borrows it from a hub. */
  source: z.enum(["own", "hub"]),
  /** Why the endpoint does not resolve, so nothing can use it. */
  problem: z.string().nullable(),
})
export type Endpoint = z.infer<typeof endpointSchema>

export const presetSchema = z.object({
  name: z.string(),
  label: z.string(),
  protocol: z.string(),
  base_url: z.string(),
  model: z.string(),
  key_url: z.string().nullable(),
  keyless: z.boolean(),
  /** Whether its server takes a vector width. */
  dimensions: z.boolean(),
})
export type Preset = z.infer<typeof presetSchema>

export const lapsedSchema = z.object({ name: z.string(), reason: z.enum(["missing", "lease_ended"]) })
export type Lapsed = z.infer<typeof lapsedSchema>

export const classReplySchema = z.object({
  active: z.string().nullable(),
  /** Why the endpoint `active` names is not used, so the class is off. */
  lapsed: lapsedSchema.optional(),
  applies: appliesSchema,
  protocols: z.array(z.string()),
  endpoints: z.array(endpointSchema),
  presets: z.array(presetSchema),
})
export type ClassReply = z.infer<typeof classReplySchema>

export const modelsReplySchema = z.object({ revision: z.string(), decisions: classReplySchema, embeddings: classReplySchema })
export type ModelsReply = z.infer<typeof modelsReplySchema>

/** An endpoint as the form sends it. A blank or absent key keeps the saved one while the address stays, and `keyless` deletes it. */
export interface EndpointDraft {
  protocol: string
  base_url: string
  model: string
  dimensions?: number
  allow_http?: boolean
  api_key?: string
  keyless?: boolean
  preset?: string
}

const revisionSchema = z.object({ revision: z.string() })

export const testedSchema = z.discriminatedUnion("outcome", [
  z.object({ outcome: z.literal("passed"), latency_ms: z.number(), model: z.string(), width: z.number().nullable(), probability: z.number().nullable() }),
  z.object({ outcome: z.literal("failed"), reason: z.string() }),
])
export type Tested = z.infer<typeof testedSchema>

export interface ModelsClient {
  read: (node: NodeId, signal?: AbortSignal) => Promise<ModelsReply>
  /** Adds or replaces `name`, while the node's models are still at `revision`, and answers the revision after. */
  save: (node: NodeId, revision: string, kind: ModelClass, name: string, draft: EndpointDraft) => Promise<string>
  remove: (node: NodeId, revision: string, kind: ModelClass, name: string) => Promise<string>
  /** Makes `name` the endpoint in use, or none when null. */
  activate: (node: NodeId, revision: string, kind: ModelClass, name: string | null) => Promise<string>
  /** Tests the saved endpoint `name`, or `draft` under that name before it is saved. */
  test: (node: NodeId, kind: ModelClass, name: string, draft?: EndpointDraft) => Promise<Tested>
}

export function modelsClient(fetch: Fetch, storage: TokenStorage): ModelsClient {
  const send = signedIn(fetch, storage)
  const write = async (path: string, method: string, revision: string, body?: unknown) => {
    const headers: Record<string, string> = { "If-Match": `"${revision}"` }
    if (body !== undefined) headers["Content-Type"] = JSON_TYPE
    const written = await send(path, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) })
    return revisionSchema.parse(await written.json()).revision
  }
  return {
    read: async (node, signal) => modelsReplySchema.parse(await (await send(modelsPath(node), { signal })).json()),
    save: (node, revision, kind, name, draft) => write(endpointPath(node, kind, name), "PUT", revision, draft),
    remove: (node, revision, kind, name) => write(endpointPath(node, kind, name), "DELETE", revision),
    activate: (node, revision, kind, name) => write(classPath(node, kind), "PUT", revision, { active: name }),
    test: async (node, kind, name, draft) => {
      const init: RequestInit = draft === undefined ? { method: "POST" } : { method: "POST", headers: { "Content-Type": JSON_TYPE }, body: JSON.stringify(draft) }
      return testedSchema.parse(await (await send(testPath(node, kind, name), init)).json())
    },
  }
}
