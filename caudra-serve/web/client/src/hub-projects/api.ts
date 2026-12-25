import { z } from "zod"

import { Refused, signedIn } from "@/lib/api"
import type { Fetch, TokenStorage } from "@/store/shell"

const JSON_TYPE = "application/json"
export const HUB_PROJECTS_PATH = "/api/hub-projects"
export const HUB_PROJECTS_REVIEW_PATH = `${HUB_PROJECTS_PATH}/review`
export const HUB_PROJECTS_MERGE_PATH = `${HUB_PROJECTS_PATH}/merge`
export const HUB_PROJECTS_BIND_PATH = `${HUB_PROJECTS_PATH}/bind`
export const HUB_PROJECTS_UNBIND_PATH = `${HUB_PROJECTS_PATH}/unbind`
export const HUB_PROJECTS_SPLIT_PATH = `${HUB_PROJECTS_PATH}/split`
/** The refusal kind of a change made at a revision the project no longer has. */
export const REVISION_CONFLICT_KIND = "revision_conflict"
/** The refusal kind of a folder on a machine that is not linked now. */
export const NODE_OFFLINE_KIND = "node_offline"
const CONFLICT_STATUS = 409
/** Whether an answer about a folder names the project the question named, so a server can refuse an outdated answer.
 * Stays off until servers take the field, which they refuse today. */
const SENDS_GUESS: boolean = false

export const hubProjectPath = (id: string) => `${HUB_PROJECTS_PATH}/${encodeURIComponent(id)}`

const bindingStateSchema = z.enum(["bound", "suggested", "pending", "refused", "stale", "absent"])
export type BindingState = z.infer<typeof bindingStateSchema>
const decidedBySchema = z.enum(["auto", "operator", "marker"])
export type DecidedBy = z.infer<typeof decidedBySchema>

const projectRefSchema = z.object({ id: z.string(), name: z.string() })
export type ProjectRef = z.infer<typeof projectRefSchema>

/** A folder bound to a project or waiting for one: on the hub's own machine while `node` is null, where `path` is
 * the whole path, else the folder's name on that node. `managed` says whether this page may decide it. */
const folderSchema = z.object({
  node: z.string().nullable(),
  label: z.string().optional(),
  managed: z.boolean(),
  local_id: z.string(),
  path: z.string(),
  state: bindingStateSchema,
  decided_by: decidedBySchema.optional(),
  candidates: z.array(projectRefSchema),
})
export type ProjectFolder = z.infer<typeof folderSchema>

const evidenceSchema = z.object({
  remotes: z.array(z.string()),
  roots: z.number(),
  names: z.array(z.string()),
  packages: z.array(z.string()),
})

const projectSchema = z.object({
  id: z.string(),
  name: z.string(),
  description: z.string(),
  kind: z.enum(["git", "folder"]),
  issued_by: z.string(),
  revision: z.number(),
  created_ms: z.number(),
  aliases: z.array(z.string()),
  evidence: evidenceSchema,
  folders: z.array(folderSchema),
})
export type HubProject = z.infer<typeof projectSchema>

const projectsReplySchema = z.object({ projects: z.array(projectSchema), unbound: z.array(folderSchema) })
export type HubProjectsReply = z.infer<typeof projectsReplySchema>

const reviewReplySchema = z.object({
  folders: z.array(folderSchema),
  merges: z.array(z.object({ from: projectRefSchema, into: projectRefSchema })),
})
export type HubProjectsReview = z.infer<typeof reviewReplySchema>

const decidedSchema = z.object({ project: z.string().nullable() })

/** A folder the operator decides, by where it lives and its id there. */
export type FolderAddress = Pick<ProjectFolder, "node" | "local_id">

export interface ProjectChange {
  name?: string
  description?: string
}

export interface HubProjectsClient {
  list: (signal?: AbortSignal) => Promise<HubProjectsReply>
  review: (signal?: AbortSignal) => Promise<HubProjectsReview>
  /** Renames or describes a project while it is still at `revision`. */
  change: (id: string, revision: number, change: ProjectChange) => Promise<void>
  remove: (id: string, revision: number) => Promise<void>
  /** Folds `from` into `into`, which keeps its id and takes `from`'s folders. */
  merge: (from: string, into: string) => Promise<void>
  bind: (folder: FolderAddress, project: string) => Promise<void>
  /** Refuses every project for the folder. */
  unbind: (folder: FolderAddress) => Promise<void>
  /** Binds the folder to `project`, which Caudra matched it with, or refuses every project for it where it does not
   * belong there. */
  answer: (folder: FolderAddress, project: string, belongs: boolean) => Promise<void>
  /** Binds the folder to a new project of its own, answering its id. */
  split: (folder: FolderAddress) => Promise<string | null>
}

/** Whether `error` refused an answer about a folder because the folder was decided meanwhile. */
export const decidedMeanwhile = (error: unknown) =>
  error instanceof Refused && error.status === CONFLICT_STATUS && (error.details as { kind?: unknown } | undefined)?.kind !== NODE_OFFLINE_KIND

export function hubProjectsClient(fetch: Fetch, storage: TokenStorage): HubProjectsClient {
  const send = signedIn(fetch, storage)
  const json = (path: string, method: string, body: unknown) => send(path, { method, headers: { "Content-Type": JSON_TYPE }, body: JSON.stringify(body) })
  const decided = async (path: string, body: unknown) => decidedSchema.parse(await (await json(path, "POST", body)).json()).project
  const folder = ({ node, local_id }: FolderAddress) => ({ node, local_id })
  return {
    list: async (signal) => projectsReplySchema.parse(await (await send(HUB_PROJECTS_PATH, { signal })).json()),
    review: async (signal) => reviewReplySchema.parse(await (await send(HUB_PROJECTS_REVIEW_PATH, { signal })).json()),
    change: async (id, revision, change) => { await json(hubProjectPath(id), "PATCH", { ...change, revision }) },
    remove: async (id, revision) => { await json(hubProjectPath(id), "DELETE", { revision }) },
    merge: async (from, into) => { await json(HUB_PROJECTS_MERGE_PATH, "POST", { from, into }) },
    bind: async (address, project) => { await decided(HUB_PROJECTS_BIND_PATH, { ...folder(address), project }) },
    unbind: async (address) => { await decided(HUB_PROJECTS_UNBIND_PATH, folder(address)) },
    answer: async (address, project, belongs) => {
      await decided(belongs ? HUB_PROJECTS_BIND_PATH : HUB_PROJECTS_UNBIND_PATH, { ...folder(address), ...(belongs && { project }), ...(SENDS_GUESS && { guess: project }) })
    },
    split: (address) => decided(HUB_PROJECTS_SPLIT_PATH, folder(address)),
  }
}
