import { z } from "zod"

import { signedIn } from "@/lib/api"
import { nodePrefix, type NodeId } from "@/lib/node"
import { appliesSchema } from "@/settings/api"
import type { Fetch, TokenStorage } from "@/store/shell"

const MODELS_PATH = "/manage/models"
const IMAGE_MODELS_PATH = "/manage/image-models"
const JSON_TYPE = "application/json"
/** The operations a node lists for what this page may do with its models. */
export const MODELS_READ_OPERATION = "models.read"
export const MODELS_WRITE_OPERATION = "models.write"
export const MODELS_TEST_OPERATION = "models.test"
/** Absent from older nodes, which cannot ask an endpoint's server for its models. */
export const MODELS_AVAILABLE_OPERATION = "models.available"
export const IMAGE_MODELS_READ_OPERATION = "image_models.read"
export const IMAGE_MODELS_WRITE_OPERATION = "image_models.write"
export const MODEL_CLASSES = ["decisions", "embeddings"] as const
export type ModelClass = (typeof MODEL_CLASSES)[number]

export const modelsPath = (node: NodeId) => `${nodePrefix(node)}${MODELS_PATH}`
export const endpointPath = (node: NodeId, kind: ModelClass, name: string) => `${modelsPath(node)}/${kind}/${encodeURIComponent(name)}`
export const classPath = (node: NodeId, kind: ModelClass) => `${modelsPath(node)}/${kind}`
export const testPath = (node: NodeId, kind: ModelClass, name: string) => `${endpointPath(node, kind, name)}/test`
export const availablePath = (node: NodeId, kind: ModelClass, name: string) => `${endpointPath(node, kind, name)}/available`
export const imageModelsPath = (node: NodeId) => `${nodePrefix(node)}${IMAGE_MODELS_PATH}`
export const availableImagesPath = (node: NodeId) => `${imageModelsPath(node)}/available`
export const renamePath = (node: NodeId, kind: ModelClass, name: string) => `${endpointPath(node, kind, name)}/rename`

/** `hub`: the hub leases the key, which the node holds in memory only. `lease_ended`: the hub lends one, but no lease is held now. */
export const keyStateSchema = z.enum(["stored", "env", "hub", "lease_ended", "none"])
export type KeyState = z.infer<typeof keyStateSchema>

export const endpointSourceSchema = z.enum(["own", "hub"])
export type EndpointSource = z.infer<typeof endpointSourceSchema>
/** The endpoint chosen for a class, the node's own or the hub's of that name, which never stands in for the other. */
export interface Choice {
  name: string
  source: EndpointSource
}

export const endpointSchema = z.object({
  name: z.string(),
  protocol: z.string(),
  /** Null when it could carry a secret, such as a password or a token in its query, so the form asks for it again. */
  base_url: z.string().nullable(),
  model: z.string(),
  dimensions: z.number().nullable(),
  key: keyStateSchema,
  /** `api_key` as written when it holds no key to hide: one whole reference, or `""` for no key. Absent from older nodes. */
  api_key_text: z.string().nullable().optional(),
  allow_http: z.boolean(),
  /** The preset whose server it calls, null for one of its own. */
  preset: z.string().nullable(),
  /** Whether the node defines it itself or borrows it from a hub. */
  source: endpointSourceSchema,
  /** Why the endpoint does not resolve, so nothing can use it. */
  problem: z.string().nullable(),
  /** On a hub, the nodes that borrow this endpoint of its own, absent while none do. */
  lent_to: z.array(z.string()).optional(),
  /** The provider its spend counts under, as written, null to infer it. Absent from older nodes. */
  usage_provider: z.string().nullable().optional(),
  /** The provider its spend counts under when it names none. */
  default_usage_provider: z.string().nullable().optional(),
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
  /** The provider an endpoint from it counts its spend under. */
  usage_provider: z.string().nullable().optional(),
})
export type Preset = z.infer<typeof presetSchema>

export const lapsedSchema = z.object({ name: z.string(), reason: z.enum(["missing", "lease_ended", "name_taken"]) })
export type Lapsed = z.infer<typeof lapsedSchema>

export const classReplySchema = z.object({
  active: z.string().nullable(),
  /** Where `active` was chosen from, absent while none is. */
  active_source: endpointSourceSchema.optional(),
  /** Why the endpoint `active` names is not used, so the class is off. */
  lapsed: lapsedSchema.optional(),
  applies: appliesSchema,
  protocols: z.array(z.string()),
  endpoints: z.array(endpointSchema),
  presets: z.array(presetSchema),
  /** Whether a typed `{env:NAME}` or `{file:PATH}` key is written as a reference. Absent from older nodes, which save
   * it as the key. */
  key_references: z.boolean().optional(),
})
export type ClassReply = z.infer<typeof classReplySchema>

export const usageProviderSchema = z.object({ slug: z.string(), name: z.string() })
export type UsageProvider = z.infer<typeof usageProviderSchema>

export const modelsReplySchema = z.object({
  revision: z.string(),
  decisions: classReplySchema,
  embeddings: classReplySchema,
  /** The providers an endpoint's spend can count under. Absent from older nodes. */
  usage_providers: z.array(usageProviderSchema).optional(),
})
export type ModelsReply = z.infer<typeof modelsReplySchema>

/** An endpoint as the form sends it. A blank or absent key keeps the saved one while the address stays, one holding an
 * `{env:}` or `{file:}` reference is written as `api_key` in place of the saved one, and `keyless` deletes it. */
export interface EndpointDraft {
  protocol: string
  base_url: string
  model: string
  dimensions?: number
  allow_http?: boolean
  api_key?: string
  keyless?: boolean
  preset?: string
  /** The provider its spend counts under, null to infer it. Absent keeps the saved one. */
  usage_provider?: string | null
}

const revisionSchema = z.object({ revision: z.string() })

export const testedSchema = z.discriminatedUnion("outcome", [
  z.object({ outcome: z.literal("passed"), latency_ms: z.number(), model: z.string(), width: z.number().nullable(), probability: z.number().nullable() }),
  z.object({ outcome: z.literal("failed"), reason: z.string() }),
])
export type Tested = z.infer<typeof testedSchema>

export const listedModelSchema = z.object({
  id: z.string(),
  /** Whether its server says it does the endpoint's job, or its name does. */
  suggested: z.boolean(),
  /** The vector widths an embedding model reports, empty when it reports none. */
  widths: z.array(z.number()),
})
export type ListedModel = z.infer<typeof listedModelSchema>

export const availableSchema = z.discriminatedUnion("outcome", [
  z.object({ outcome: z.literal("listed"), models: z.array(listedModelSchema) }),
  z.object({ outcome: z.literal("failed"), reason: z.string() }),
])
export type Available = z.infer<typeof availableSchema>

export const imageChoiceSchema = z.object({
  /** `<backend>/<model>`. */
  model: z.string(),
  label: z.string(),
  /** The backend's display name. */
  backend: z.string(),
  price: z.string().nullable(),
  /** How to sign the backend in, null while it is. */
  login_hint: z.string().nullable(),
})
export type ImageChoice = z.infer<typeof imageChoiceSchema>

export const imageModelsReplySchema = z.object({
  /** The model picked here or in `/model`, null for the default. */
  picked: z.string().nullable(),
  /** The model the next image uses, null when the node can use none. */
  in_use: z.object({ model: z.string(), source: z.enum(["picked", "configured", "automatic"]) }).nullable(),
  choices: z.array(imageChoiceSchema),
})
export type ImageModelsReply = z.infer<typeof imageModelsReplySchema>

/** The models the signed-in backends list beyond the reply's choices, and each backend that did not answer. */
export const availableImagesSchema = z.object({
  choices: z.array(imageChoiceSchema),
  failures: z.array(z.object({ backend: z.string(), reason: z.string() })),
})
export type AvailableImages = z.infer<typeof availableImagesSchema>

export interface ModelsClient {
  read: (node: NodeId, signal?: AbortSignal) => Promise<ModelsReply>
  /** Adds or replaces `name`, while the node's models are still at `revision`, and answers the revision after. */
  save: (node: NodeId, revision: string, kind: ModelClass, name: string, draft: EndpointDraft) => Promise<string>
  remove: (node: NodeId, revision: string, kind: ModelClass, name: string) => Promise<string>
  /** Renames the node's own `name` to `to`, with its saved key and the choice of it. */
  rename: (node: NodeId, revision: string, kind: ModelClass, name: string, to: string) => Promise<string>
  /** Makes `choice` the endpoint in use, or none when null. */
  activate: (node: NodeId, revision: string, kind: ModelClass, choice: Choice | null) => Promise<string>
  /** Tests the saved endpoint `name`, or `draft` under that name before it is saved. */
  test: (node: NodeId, kind: ModelClass, name: string, draft?: EndpointDraft) => Promise<Tested>
  /** Asks the server of `draft`, whose model may be blank, for its models. The saved key of `name` signs it while the address stays. */
  available: (node: NodeId, kind: ModelClass, name: string, draft: EndpointDraft) => Promise<Available>
  readImages: (node: NodeId, signal?: AbortSignal) => Promise<ImageModelsReply>
  /** Picks the image model, or hands the choice back when null. */
  pickImage: (node: NodeId, model: string | null) => Promise<ImageModelsReply>
  availableImages: (node: NodeId) => Promise<AvailableImages>
}

export function modelsClient(fetch: Fetch, storage: TokenStorage): ModelsClient {
  const send = signedIn(fetch, storage)
  const write = async (path: string, method: string, revision: string, body?: unknown) => {
    const headers: Record<string, string> = { "If-Match": `"${revision}"` }
    if (body !== undefined) headers["Content-Type"] = JSON_TYPE
    const written = await send(path, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) })
    return revisionSchema.parse(await written.json()).revision
  }
  const sending = (method: string, body: unknown): RequestInit => ({ method, headers: { "Content-Type": JSON_TYPE }, body: JSON.stringify(body) })
  return {
    read: async (node, signal) => modelsReplySchema.parse(await (await send(modelsPath(node), { signal })).json()),
    save: (node, revision, kind, name, draft) => write(endpointPath(node, kind, name), "PUT", revision, draft),
    remove: (node, revision, kind, name) => write(endpointPath(node, kind, name), "DELETE", revision),
    rename: (node, revision, kind, name, to) => write(renamePath(node, kind, name), "POST", revision, { to }),
    activate: (node, revision, kind, choice) => write(classPath(node, kind), "PUT", revision, choice === null ? { active: null } : { active: choice.name, source: choice.source }),
    test: async (node, kind, name, draft) => {
      const init = draft === undefined ? { method: "POST" } : sending("POST", draft)
      return testedSchema.parse(await (await send(testPath(node, kind, name), init)).json())
    },
    available: async (node, kind, name, draft) => availableSchema.parse(await (await send(availablePath(node, kind, name), sending("POST", draft))).json()),
    readImages: async (node, signal) => imageModelsReplySchema.parse(await (await send(imageModelsPath(node), { signal })).json()),
    pickImage: async (node, model) => imageModelsReplySchema.parse(await (await send(imageModelsPath(node), sending("PUT", { model }))).json()),
    availableImages: async (node) => availableImagesSchema.parse(await (await send(availableImagesPath(node), { method: "POST" })).json()),
  }
}
