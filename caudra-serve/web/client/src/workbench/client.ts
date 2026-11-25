import { z } from "zod"
import {
  caudraMountsSchema, commandSchema, commitDetailSchema, conflictSchema, diffSchema, diffStructureSchema, errorSchema, eventSchema, graphSchema, hashSchema,
  originsSchema, quickOpenSchema, rangeSchema, refsSchema, replaceApplySchema, replacePreviewSchema, stashesSchema, statusSchema, streamSchema, ticketSchema,
  treeSchema, undoCommitSchema, uploadCheckSchema, VERSION_FIELD, versionHashSchema,
  type CommitOrigins, type CommitRequest, type DiffQuery, type FetchRequest, type GraphQuery, type PullRequest, type PushRequest, type ReplaceApplyRequest, type ReplaceRequest, type ResolveRequest,
  type FileDiff, type HunkRequest, type SearchInput, type StashEntry, type StashRequest, type Stream, type TagRequest, type UploadCheck, type WorkbenchEvent,
} from "./schema"
import { nodePrefix, type NodeId } from "@/lib/node"
import { downloadTicketSchema } from "@/media/schema"
import { instancePath } from "@/nodes/routing"
import { INVALID_MESSAGE_CLOSE, openSocket, type Socket } from "@/transport/socket"

const PROTOCOL = "caudra.workbench"
const BAD_FRAME = "The server sent an invalid workbench event"
/** How many paths the server checks for an upload in one request. */
const UPLOAD_CHECK_LIMIT = 10_000
/** The `read` reply header that says whether the file holds binary bytes. */
export const BINARY_HEADER = "x-caudra-binary"

export class WorkbenchError extends Error {
  readonly status: number
  /** The refusal's JSON body, for a caller that needs more than its message. */
  readonly body: unknown
  constructor(status: number, message: string, body?: unknown) { super(message); this.status = status; this.body = body }
}

export type FileRead = { status: 304; hash: string } | {
  status: 200 | 206
  hash: string
  etag: string
  binary: boolean
  contentType: string
  contentRange: string | null
  bytes: ArrayBuffer
}

type Options = {
  token: () => string | null
  /** The node whose worktree it is, the server's own when absent. */
  node?: NodeId
  instance?: string
  fetch?: (path: string, init?: RequestInit) => Promise<Response>
  /** The sessions the hub's own node says made `commits`, for a worktree a
   * terminal on the hub's machine serves: it names only the sessions it has
   * open, and the hub reads the same store. */
  originsFrom?: (commits: string[]) => Promise<CommitOrigins>
}
type ReadOptions = { include_ignored?: boolean; etag?: string; range?: string; signal?: AbortSignal }
/** A diff with the ETag that names it, which a later read sends to skip an unchanged reply. */
export type CachedDiff = { value: FileDiff; etag: string }

export function workbenchClient(id: string, options: Options) {
  const prefix = `${nodePrefix(options.node)}/worktrees/${encodeURIComponent(id)}/`
  const fetch = options.fetch ?? globalThis.fetch.bind(globalThis)
  const path = (suffix: string, query: Record<string, string | number | boolean | undefined> = {}) => {
    const parameters = new URLSearchParams()
    for (const [name, value] of Object.entries(query)) if (value !== undefined) parameters.set(name, String(value))
    const encoded = parameters.toString()
    return instancePath(`${prefix}${suffix}${encoded ? `?${encoded}` : ""}`, options.instance)
  }
  const authorization = () => {
    const token = options.token()
    return token ? `Bearer ${token}` : null
  }
  const request = async (url: string, init: RequestInit = {}) => {
    const headers = new Headers(init.headers)
    const bearer = authorization()
    if (bearer) headers.set("Authorization", bearer)
    const response = await fetch(url, { ...init, headers, redirect: "error" })
    if (!response.ok && response.status !== 304) {
      const body = await response.text()
      let message = body || `${response.status} ${response.statusText}`
      let parsed: unknown
      try { parsed = JSON.parse(body); message = errorSchema.parse(parsed).error } catch {}
      throw new WorkbenchError(response.status, message, parsed)
    }
    return response
  }
  const get = async <T>(schema: z.ZodType<T>, suffix: string, query?: Record<string, string | number | boolean | undefined>) => {
    const response = await request(path(suffix, query))
    return schema.parse(await response.json())
  }
  const post = (suffix: string, body: unknown = {}) => request(path(suffix), {
    method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body),
  })
  const command = async (suffix: string, body?: unknown) => commandSchema.parse(await (await post(`git/${suffix}`, body)).json())
  const originsFrom = options.originsFrom
  const hubOrigins = async (commits: string[]): Promise<CommitOrigins> => {
    if (!originsFrom || commits.length === 0) return {}
    try {
      return await originsFrom(commits)
    } catch (error) {
      console.debug("Caudra did not read which sessions made these commits", error)
      return {}
    }
  }

  return {
    worktreeId: id,
    node: options.node,
    instance: options.instance,
    /** Whether the hub's own node fills in the sessions that made commits. */
    originsFromHub: originsFrom !== undefined,
    templates: (base: string, locations: { files: string[]; directories: string[]; preferred: string | null }) => get(z.object({ items: z.array(z.object({ name: z.string(), path: z.string(), body: z.string() })) }), "change-request-templates", { base, files: JSON.stringify(locations.files), directories: JSON.stringify(locations.directories), preferred: locations.preferred ?? undefined }),
    async publish(body: { https_url: string; ssh_url: string | null; remote: string }) {
      return z.object({ remote: z.string(), pushed: z.boolean(), output: z.string() }).parse(await (await post("git/publish", body)).json())
    },
    tree: (filePath = "", include_ignored = false) => get(treeSchema, "tree", { path: filePath, include_ignored }),
    caudraMounts: () => get(caudraMountsSchema, "caudra"),
    quickOpen: (q: string, include_ignored = false, limit = 50) => get(quickOpenSchema, "quick-open", { q, include_ignored, limit }),
    status: () => get(statusSchema, "git/status"),
    async graph(query: GraphQuery = {}) {
      const page = await get(graphSchema, "git/graph", { ...query, hide_remotes: query.source === "all" && query.hide_remotes?.length ? JSON.stringify(query.hide_remotes) : undefined })
      const unnamed = page.commits.map(commit => commit.id).filter(id => !Object.hasOwn(page.origins, id))
      return { ...page, origins: { ...await hubOrigins(unnamed), ...page.origins } }
    },
    origins: async (commits: string[]) => (await get(originsSchema, "git/origins", { commits: commits.join(",") })).origins,
    refs: () => get(refsSchema, "git/refs"),
    async commitDetail(commitId: string) {
      const detail = await get(commitDetailSchema, "git/commit", { id: commitId })
      return detail.origin ? detail : { ...detail, origin: (await hubOrigins([detail.id]))[detail.id] ?? null }
    },
    range: (base: string, head: string) => get(rangeSchema, "git/range", { base, head }),
    stashes: () => get(stashesSchema, "git/stashes"),
    async diff(query: DiffQuery, cached?: CachedDiff): Promise<CachedDiff> {
      const response = await request(path("git/diff", { ...query }), { headers: cached ? { "If-None-Match": cached.etag } : {} })
      if (response.status === 304 && cached) return cached
      return { value: diffSchema.parse(await response.json()), etag: response.headers.get("etag") ?? "" }
    },
    /** The structure of `text` against the old side of the diff `query` names. */
    async previewDiff(query: DiffQuery & { text: string }) {
      return diffStructureSchema.parse(await (await post("git/diff/preview", query)).json())
    },
    /** One side's bytes of the diff `query` names, or `range` of them. */
    blob: (query: DiffQuery, side: "old" | "new", { range, signal }: { range?: string; signal?: AbortSignal } = {}) =>
      request(path("git/blob", { ...query, side }), { headers: range ? { Range: range } : {}, signal }),
    conflict: (filePath: string) => get(conflictSchema, "git/conflict", { path: filePath }),
    async resolve(resolution: ResolveRequest) { await post("git/resolve", resolution) },
    async read(filePath: string, readOptions: ReadOptions = {}): Promise<FileRead> {
      const headers = new Headers()
      if (readOptions.etag) headers.set("If-None-Match", readOptions.etag)
      if (readOptions.range) headers.set("Range", readOptions.range)
      const response = await request(path("read", { path: filePath, include_ignored: readOptions.include_ignored }), { headers, signal: readOptions.signal })
      const hash = hashSchema.parse({ hash: response.headers.get("x-caudra-content-hash") }).hash
      if (response.status === 304) return { status: 304, hash }
      const status = z.union([z.literal(200), z.literal(206)]).parse(response.status)
      return { status, hash, etag: response.headers.get("etag") ?? "", binary: response.headers.get(BINARY_HEADER) === "true", contentType: response.headers.get("content-type") ?? "application/octet-stream", contentRange: response.headers.get("content-range"), bytes: await response.arrayBuffer() }
    },
    /** Where `read` fetches `filePath` from, for a reader that asks for its own ranges through `send`. */
    readUrl: (filePath: string, include_ignored = false) => path("read", { path: filePath, include_ignored }),
    /** The type, length and version of the PDF, audio or video file `filePath` names, which a
     * viewer streams at that version from `previewUrl`. */
    async probe(filePath: string, include_ignored = false): Promise<Stream> {
      const { headers } = await request(path("preview", { path: filePath, include_ignored }), { method: "HEAD" })
      return streamSchema.parse({ contentType: headers.get("content-type"), bytes: headers.get("content-length"), version: headers.get("etag") })
    },
    /** Where a viewer reads `filePath` in ranges through `send`, refused with 412 once the file has
     * left `version`. */
    previewUrl: (filePath: string, version: string, include_ignored = false) => path("preview", { path: filePath, include_ignored, [VERSION_FIELD]: version }),
    /** The SHA-256 of `filePath` at `version`, refused with 412 once the file has left it. */
    hash: (filePath: string, version: string, include_ignored = false) => get(versionHashSchema, "hash", { path: filePath, include_ignored, [VERSION_FIELD]: version }),
    /** A request on this worktree's node as this device, which throws the server's refusal. */
    send: request,
    url: path,
    async write(path: string, contents: string, expected_hash: string, include_ignored = false) {
      return hashSchema.parse(await (await post("write", { path, contents, expected_hash, include_ignored })).json())
    },
    /** Writes `bytes` to `path` over the file whose hash is `expected_hash`, or, with null, as a
     * new file and the folders above it, refused with 409 when something is there. */
    async writeBytes(filePath: string, bytes: BodyInit, expected_hash: string | null, include_ignored = false) {
      const url = path("write-bytes", { path: filePath, expected_hash: expected_hash ?? undefined, include_ignored })
      return hashSchema.parse(await (await request(url, { method: "PUT", body: bytes })).json())
    },
    async replacePreview(request: ReplaceRequest) {
      return replacePreviewSchema.parse(await (await post("replace/preview", request)).json())
    },
    async replaceApply(request: ReplaceApplyRequest) {
      return replaceApplySchema.parse(await (await post("replace/apply", request)).json())
    },
    async create(path: string, directory = false) { await post("create", { path, directory }) },
    /** Creates `path` holding `contents`, and the folders above it, refused with 409 when it exists. */
    async createFile(path: string, contents: string) {
      return hashSchema.parse(await (await post("create", { path, contents, parents: true })).json())
    },
    async rename(from: string, to: string) { await post("rename", { from, to }) },
    /** A link that downloads the file `path` names, or the folder as a zip archive. */
    async downloadTicket(path: string, include_ignored = false) {
      return downloadTicketSchema.parse(await (await post("download-ticket", { path, include_ignored })).json())
    },
    async delete(path: string, include_ignored = false) { await post("delete", { path, include_ignored }) },
    /** Where a `PUT` of a file's bytes uploads it to `path`, replacing a file there only with `replace`. */
    uploadUrl: (filePath: string, replace: boolean) => path("upload", { path: filePath, replace }),
    /** Which of `paths` hold a file an upload would replace, and which an upload can never write. */
    async uploadCheck(paths: string[]): Promise<UploadCheck> {
      const checked: UploadCheck = { existing: [], blocked: [] }
      for (let start = 0; start < paths.length; start += UPLOAD_CHECK_LIMIT) {
        const reply = uploadCheckSchema.parse(await (await post("upload/check", { paths: paths.slice(start, start + UPLOAD_CHECK_LIMIT) })).json())
        checked.existing.push(...reply.existing)
        checked.blocked.push(...reply.blocked)
      }
      return checked
    },
    /** The `Authorization` value this device sends, for a request made outside `send`. */
    authorization,
    async stage(paths: string[]) { await post("git/stage", { paths }) },
    async unstage(paths: string[]) { await post("git/unstage", { paths }) },
    async discard(paths: string[]) { await post("git/discard", { paths }) },
    async hunk(request: HunkRequest) { await post("git/hunk", request) },
    commit: (request: CommitRequest) => command("commit", request),
    async undoCommit() { return undoCommitSchema.parse(await (await post("git/undo-commit")).json()) },
    fetchRemote: (request: FetchRequest = {}) => command("fetch", request),
    push: (request: PushRequest = {}) => command("push", request),
    pull: (request: PullRequest = {}) => command("pull", request),
    switchBranch: (branch: string, refuse_dirty?: string) => command("switch", { branch, ...(refuse_dirty ? { refuse_dirty } : {}) }),
    /** Switches to a remote branch's local branch, moved up to it first. */
    fastForwardSwitch: (branch: string) => command("switch", { branch, fast_forward: true }),
    createBranch: (name: string, from?: string) => command("branch", { name, from }),
    deleteBranch: (name: string, force = false) => command("branch/delete", { name, force }),
    deleteTag: (name: string) => command("tag/delete", { name }),
    deleteRemoteBranch: (name: string) => command("remote-branch/delete", { name }),
    checkoutDetached: (commitId: string) => command("checkout-detached", { id: commitId }),
    tag: (request: TagRequest) => command("tag", request),
    cherryPick: (commitId: string) => command("cherry-pick", { id: commitId }),
    stash: (request: StashRequest = {}) => command("stash", request),
    stashApply: (entry: StashEntry) => command("stash/apply", entry),
    stashPop: (entry: StashEntry) => command("stash/pop", entry),
    stashDrop: (entry: StashEntry) => command("stash/drop", entry),
    async connect(kind: "watch" | "search", onEvent: (event: WorkbenchEvent) => void, origin: string, include_ignored = false) {
      const { ticket } = ticketSchema.parse(await (await post(`${kind}/ticket`)).json())
      const url = new URL(path(`${kind}/connect`, { include_ignored }), origin)
      url.protocol = url.protocol === "https:" ? "wss:" : "ws:"
      const socket = openSocket(url, [PROTOCOL, `caudra.ticket.${ticket}`])
      socket.addEventListener("message", event => {
        let parsed: WorkbenchEvent
        try { parsed = eventSchema.parse(JSON.parse(String(event.data))) }
        catch { socket.close(INVALID_MESSAGE_CLOSE, BAD_FRAME); return }
        onEvent(parsed)
      })
      return socket
    },
  }
}

export function sendSearch(socket: Socket, input: SearchInput) {
  socket.send(JSON.stringify(input))
}
