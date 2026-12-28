import { z } from "zod"

import { HUB_PROJECTS_PATH } from "@/hub-projects/api"
import { signedIn } from "@/lib/api"
import { nodePrefix, type NodeId } from "@/lib/node"
import type { SpaceId } from "@/spaces/api"
import type { Fetch, TokenStorage } from "@/store/shell"

const JSON_TYPE = "application/json"
export const HUB_MEMORY_PATH = "/api/memory"
const NODE_MEMORY_PATH = "/manage/memory"
export const HUB_MEMORY_ASSIGNMENTS_PATH = `${HUB_MEMORY_PATH}/assignments`
/** The operations a node lists for what its Memory page may do. */
export const MEMORY_READ_OPERATION = "memory.read"
export const MEMORY_WRITE_OPERATION = "memory.write"
/** What a project's own memory's id starts with. */
export const LOCAL_PREFIX = "local:"
/** The collection every project falls back to, which stays. */
export const DEFAULT_COLLECTION = "default"
/** The most notes one bulk action names. */
export const MAX_BULK_ITEMS = 1024

/** Whose memory a request reaches: a node's through the hub's `/manage` forwarding, or with `HUB_MEMORY` the hub's own
 * device API, which alone shares collections with nodes. */
export const HUB_MEMORY = null
export type MemoryOwner = NodeId | typeof HUB_MEMORY

export const memoryRoot = (owner: MemoryOwner) => (owner === HUB_MEMORY ? HUB_MEMORY_PATH : `${nodePrefix(owner)}${NODE_MEMORY_PATH}`)
export const collectionsPath = (owner: MemoryOwner) => `${memoryRoot(owner)}/collections`
export const collectionPath = (owner: MemoryOwner, id: string) => `${collectionsPath(owner)}/${encodeURIComponent(id)}`
export const notePath = (owner: MemoryOwner, id: string, name: string) => `${collectionPath(owner, id)}/notes/${encodeURIComponent(name)}`
export const bulkPath = (owner: MemoryOwner) => `${memoryRoot(owner)}/bulk`

const memberSchema = z.object({ id: z.string(), label: z.string(), online: z.boolean(), memory_allowed: z.boolean() })
export type MemoryNode = z.infer<typeof memberSchema>

const targetSchema = z.object({ project: z.string(), subpath: z.string().optional() })
export type MemoryTarget = z.infer<typeof targetSchema>

const targetProjectSchema = z.object({
  id: z.string(),
  name: z.string(),
  description: z.string().optional(),
  aliases: z.array(z.string()),
  /** The folders bound to it on each machine, which only the hub tells. `node` is null for the hub itself, and `local_id`
   * the name of the folder's state directory there. */
  folders: z.array(z.object({ node: z.string().nullable(), local_id: z.string() })).optional(),
})
const targetProjectsSchema = z.object({ projects: z.array(targetProjectSchema) })
export type TargetProject = z.infer<typeof targetProjectSchema>

const collectionSchema = z.object({
  id: z.string(),
  generation: z.string().nullish(),
  /** The state directory name of the project a local collection is. */
  project: z.string().optional(),
  /** The ID of the project a local collection belongs to, which decides its space. Absent for one of no project, while there is no space besides General, and from older machines. */
  project_id: z.string().optional(),
  kind: z.enum(["local", "shared"]),
  description: z.string(),
  belongs: z.string(),
  excludes: z.string(),
  sensitive: z.boolean(),
  used_here: z.boolean().optional(),
  everywhere: z.boolean(),
  targets: z.array(targetSchema),
  created_by: z.string(),
  origin_node: z.string().nullish(),
  created_ms: z.number(),
  updated_ms: z.number(),
  revision: z.number(),
  note_count: z.number(),
  /** Roughly how many tokens its notes take in a prompt. */
  tokens: z.number(),
  members: z.array(memberSchema),
  /** The hub the machine mirrors it from, whose row it is. */
  mirrored_from: z.string().optional(),
})
export type MemoryCollection = z.infer<typeof collectionSchema>

const catalogSchema = z.object({ revision: z.string(), collections: z.array(collectionSchema) })
export type MemoryCatalog = z.infer<typeof catalogSchema>

const originSchema = z.object({
  kind: z.enum(["session", "external", "import", "learner", "dream", "revert", "synced"]),
  session: z.string().optional(),
  run: z.number().optional(),
})
export type NoteOrigin = z.infer<typeof originSchema>

const noteSchema = z.object({ name: z.string(), tokens: z.number(), revision: z.number(), updated_ms: z.number(), origin: originSchema, model: z.string().optional() })
export type MemoryNote = z.infer<typeof noteSchema>

const detailSchema = collectionSchema.extend({ notes: z.array(noteSchema) })
const moveReviewSchema = z.object({ token: z.string().min(1), source: detailSchema, target: detailSchema })
export type MemoryCollectionDetail = z.infer<typeof detailSchema>

const noteTextSchema = noteSchema.extend({ body: z.string() })
export type MemoryNoteText = z.infer<typeof noteTextSchema>

const bulkOutcomeSchema = z.enum(["moved", "deleted", "stale", "taken", "missing", "refused"])
export type BulkOutcome = z.infer<typeof bulkOutcomeSchema>
const bulkReplySchema = z.object({
  results: z.array(z.object({ collection: z.string(), name: z.string(), outcome: bulkOutcomeSchema, detail: z.string().optional() })),
})
export type MemoryBulkResult = z.infer<typeof bulkReplySchema>["results"][number]

const assignmentsSchema = z.object({
  revision: z.string(),
  assignments: z.array(z.object({ collection: z.string(), nodes: z.array(z.string()) })),
  nodes: z.array(memberSchema),
})
export type MemoryAssignments = z.infer<typeof assignmentsSchema>

const memberOutcomeSchema = z.enum(["added", "removed", "unchanged", "refused"])
export type MemberOutcome = z.infer<typeof memberOutcomeSchema>
const assignedSchema = z.object({
  revision: z.string(),
  results: z.array(z.object({ collection: z.string(), node: z.string(), outcome: memberOutcomeSchema, reason: z.string().optional() })),
})
export type MemberResult = z.infer<typeof assignedSchema>["results"][number]

/** What a collection says that an operator may change: text, and for a shared one where it shows. */
export interface CollectionFields {
  description: string
  belongs: string
  excludes: string
  sensitive: boolean
  everywhere: boolean
  targets: MemoryTarget[]
}

/** `space` is where the collection goes, General when left out. */
export type CollectionDraft = CollectionFields & { name: string; space?: SpaceId }
export type CollectionPatch = Partial<CollectionFields>

const placementSchema = z.object({
  projects: z.array(z.object({ id: z.string(), label: z.string() })),
  project: z.string().nullable(),
  up_to_date: z.boolean(),
  review: z.object({
    id: z.number(),
    status: z.enum(["queued", "running", "completed", "stale", "superseded"]),
    total: z.number(), reviewed: z.number(), moved: z.number(), proposed: z.number(), skipped: z.number(), failed: z.number(),
  }).nullable(),
})
export type PlacementStatus = z.infer<typeof placementSchema>
export const UNATTENDED_POLICY = "configured-audience-v1"
export interface PlacementRequest {
  project: string
  policy: typeof UNATTENDED_POLICY
}
const placementPath = (owner: MemoryOwner, id: string) => `${collectionPath(owner, id)}/placement-review`

export const ACTIVITY_ACTION_KINDS = ["created", "edited", "deleted", "moved"] as const
export type ActivityAction = (typeof ACTIVITY_ACTION_KINDS)[number]
/** Who an activity filter keeps: a writer kind, placement reviews, or the operator's own edits and imports. */
export const ACTIVITY_WRITERS = ["learner", "dream", "placement", "session", "operator", "synced"] as const
export type ActivityWriter = (typeof ACTIVITY_WRITERS)[number]

const activityEntrySchema = z.object({
  at_ms: z.number(),
  /** Where the note is now: for a move, its destination. */
  collection: z.string(),
  name: z.string(),
  action: z.enum(ACTIVITY_ACTION_KINDS),
  from: z.string().nullish(),
  to: z.string().nullish(),
  origin: originSchema,
  model: z.string().nullish(),
  placement: z.boolean().nullish(),
  /** Whether the note is in `collection` now. Servers before it leave it out, and then no note links. */
  present: z.boolean().default(false),
})
export type MemoryActivityEntry = z.infer<typeof activityEntrySchema>
const activitySchema = z.object({ entries: z.array(activityEntrySchema), next: z.string().nullable() })
export type MemoryActivityPage = z.infer<typeof activitySchema>
/** Which entries to read, newest first: one collection's, moves out of it included, or every collection's, of one
 * action or writer when named. */
export interface ActivityQuery {
  collection: string | null
  action: ActivityAction | null
  by: ActivityWriter | null
  before: string | null
  limit: number
}
export const activityPath = (owner: MemoryOwner, { collection, action, by, before, limit }: ActivityQuery) => {
  const named = Object.entries({ collection, action, by, before }).filter((entry): entry is [string, string] => entry[1] !== null)
  return `${memoryRoot(owner)}/activity?${new URLSearchParams([...named, ["limit", String(limit)]])}`
}

/** The longest query the search takes. */
export const MAX_SEARCH_QUERY = 200
const highlightsSchema = z.array(z.tuple([z.number(), z.number()]))
const matchSchema = <F extends z.ZodType>(field: F) => z.object({ field, text: z.string(), highlights: highlightsSchema })
const searchReplySchema = z.object({
  collections: z.array(z.object({
    id: z.string(),
    kind: z.enum(["shared", "local"]),
    project: z.string().optional(),
    description: z.string(),
    note_count: z.number(),
    match: matchSchema(z.enum(["name", "description", "belongs", "excludes"])),
  })),
  notes: z.array(z.object({
    collection: z.string(),
    name: z.string(),
    heading: z.string().nullish(),
    tokens: z.number(),
    updated_ms: z.number(),
    match: matchSchema(z.enum(["name", "heading", "body"])),
  })),
  truncated: z.boolean(),
})
export type MemorySearchReply = z.infer<typeof searchReplySchema>
export type CollectionHit = MemorySearchReply["collections"][number]
export type NoteHit = MemorySearchReply["notes"][number]
/** Half-open UTF-16 ranges into a match's text, sorted. */
export type Highlights = z.infer<typeof highlightsSchema>
/** What to search for: every collection and note, or with `collection` only that collection's notes. */
export interface SearchQuery {
  q: string
  collection?: string
  /** Keeps only what the agents of this space may use. Older machines ignore it. */
  space?: SpaceId
  limit?: number
}
export const searchPath = (owner: MemoryOwner, { q, collection, space, limit }: SearchQuery) => {
  const params = new URLSearchParams({ q })
  if (collection !== undefined) params.set("collection", collection)
  if (space !== undefined) params.set("space", space)
  if (limit !== undefined) params.set("limit", String(limit))
  return `${memoryRoot(owner)}/search?${params}`
}

export interface BulkItem {
  collection: string
  name: string
  revision: number
}

export type BulkRequest = { action: "move"; to: string; items: BulkItem[]; review?: { project: string; token: string } } | { action: "delete"; items: BulkItem[] }

export interface AssignmentChange {
  collection: string
  add: string[]
  remove: string[]
}

export interface MemoryClient {
  reviewMove: (from: string, to: string, project: string) => Promise<z.infer<typeof moveReviewSchema>>
  placement: (owner: MemoryOwner, id: string, project: string | null, signal?: AbortSignal, job?: number) => Promise<PlacementStatus>
  startPlacement: (owner: MemoryOwner, id: string, revision: number, request: PlacementRequest) => Promise<PlacementStatus>
  targetProjects: (owner: MemoryOwner, signal?: AbortSignal) => Promise<TargetProject[]>
  collections: (owner: MemoryOwner, signal?: AbortSignal) => Promise<MemoryCatalog>
  collection: (owner: MemoryOwner, id: string, signal?: AbortSignal) => Promise<MemoryCollectionDetail>
  /** Creates a shared collection on the hub, refused when one of its name exists. */
  create: (draft: CollectionDraft) => Promise<MemoryCollection>
  /** Changes what collection `id` says while its row is at `revision`. */
  change: (owner: MemoryOwner, id: string, revision: number, patch: CollectionPatch) => Promise<MemoryCollection>
  /** Deletes shared collection `id` on the hub at `revision`, its notes too when `withNotes`. */
  remove: (id: string, revision: number, withNotes: boolean, generation: string) => Promise<void>
  note: (owner: MemoryOwner, id: string, name: string, signal?: AbortSignal) => Promise<MemoryNoteText>
  /** Writes note `name` at `revision`, or creates it when `revision` is null. */
  writeNote: (owner: MemoryOwner, id: string, name: string, revision: number | null, body: string) => Promise<MemoryNoteText>
  deleteNote: (owner: MemoryOwner, id: string, name: string, revision: number) => Promise<void>
  /** Moves or deletes many notes while the catalog reads at `catalogRevision`. */
  bulk: (owner: MemoryOwner, catalogRevision: string, request: BulkRequest) => Promise<MemoryBulkResult[]>
  assignments: (signal?: AbortSignal) => Promise<MemoryAssignments>
  /** Adds and removes nodes of shared collections while the catalog reads at `catalogRevision`. */
  assign: (catalogRevision: string, changes: AssignmentChange[]) => Promise<{ revision: string; results: MemberResult[] }>
  activity: (owner: MemoryOwner, query: ActivityQuery, signal?: AbortSignal) => Promise<MemoryActivityPage>
  search: (owner: MemoryOwner, query: SearchQuery, signal?: AbortSignal) => Promise<MemorySearchReply>
}

export function memoryClient(fetch: Fetch, storage: TokenStorage): MemoryClient {
  const send = signedIn(fetch, storage)
  const read = async (path: string, signal?: AbortSignal) => (await send(path, { signal })).json()
  const json = async (path: string, method: string, body: unknown, precondition: Record<string, string>) =>
    (await send(path, { method, headers: { "Content-Type": JSON_TYPE, ...precondition }, body: JSON.stringify(body) })).json()
  const absent = { "If-None-Match": "*" }
  const at = (revision: number | string) => ({ "If-Match": `"${revision}"` })
  return {
    reviewMove: async (from, to, project) => moveReviewSchema.parse(await read(`${HUB_MEMORY_PATH}/move-review?from=${encodeURIComponent(from)}&to=${encodeURIComponent(to)}&project=${encodeURIComponent(project)}`)),
    placement: async (owner, id, project, signal, job) => {
      const query = [project !== null && `project=${encodeURIComponent(project)}`, job !== undefined && `job=${job}`].filter(Boolean).join("&")
      return placementSchema.parse(await read(`${placementPath(owner, id)}${query ? `?${query}` : ""}`, signal))
    },
    startPlacement: async (owner, id, revision, request) => placementSchema.parse(await json(placementPath(owner, id), "POST", request, at(revision))),
    targetProjects: async (owner, signal) => targetProjectsSchema.parse(await read(owner === HUB_MEMORY ? HUB_PROJECTS_PATH : `${memoryRoot(owner)}/projects`, signal)).projects,
    collections: async (owner, signal) => catalogSchema.parse(await read(collectionsPath(owner), signal)),
    collection: async (owner, id, signal) => detailSchema.parse(await read(collectionPath(owner, id), signal)),
    create: async (draft) => collectionSchema.parse(await json(collectionsPath(HUB_MEMORY), "POST", draft, absent)),
    change: async (owner, id, revision, patch) => collectionSchema.parse(await json(collectionPath(owner, id), "PATCH", patch, at(revision))),
    remove: async (id, revision, withNotes, generation) => {
      await send(`${collectionPath(HUB_MEMORY, id)}${withNotes ? "?with_notes=true" : ""}`, { method: "DELETE", headers: { ...at(revision), "If-Collection-Generation": generation } })
    },
    note: async (owner, id, name, signal) => noteTextSchema.parse(await read(notePath(owner, id, name), signal)),
    writeNote: async (owner, id, name, revision, body) => noteTextSchema.parse(await json(notePath(owner, id, name), "PUT", { body }, revision === null ? absent : at(revision))),
    deleteNote: async (owner, id, name, revision) => { await send(notePath(owner, id, name), { method: "DELETE", headers: at(revision) }) },
    bulk: async (owner, catalogRevision, request) => bulkReplySchema.parse(await json(bulkPath(owner), "POST", request, at(catalogRevision))).results,
    assignments: async (signal) => assignmentsSchema.parse(await read(HUB_MEMORY_ASSIGNMENTS_PATH, signal)),
    assign: async (catalogRevision, changes) => assignedSchema.parse(await json(HUB_MEMORY_ASSIGNMENTS_PATH, "POST", { changes }, at(catalogRevision))),
    activity: async (owner, query, signal) => activitySchema.parse(await read(activityPath(owner, query), signal)),
    search: async (owner, query, signal) => searchReplySchema.parse(await read(searchPath(owner, query), signal)),
  }
}
