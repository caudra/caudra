import { z } from "zod"
import {
  caudraMountsSchema, commandSchema, commitDetailSchema, compareSchema, conflictSchema, diffSchema, diffStructureSchema, errorSchema, eventSchema, graphSchema, hashSchema,
  mergeabilitySchema, originsSchema, quickOpenSchema, rangeSchema, refsSchema, replaceApplySchema, replacePreviewSchema, stashesSchema, statusSchema, streamSchema, summarySchema, ticketSchema,
  treeSchema, undoCommitSchema, uploadCheckSchema, VERSION_FIELD, versionHashSchema,
  type CommitOrigins, type CommitRequest, type CompareQuery, type DiffQuery, type MergePreviewQuery, type MergeRequest, type FetchRequest, type GraphQuery, type PullRequest, type PushRequest, type ReplaceApplyRequest, type ReplaceRequest, type ResolveRequest,
  type FileDiff, type GitOperation, type HunkRequest, type SearchInput, type StashEntry, type StashRequest, type Stream, type TagRequest, type UploadCheck, type WorkbenchEvent,
} from "./schema"
import { TYPST_HEAD_HEADER, typstCreatedSchema, typstPlanSchema, typstReply, typstTemplatesSchema, type TypstPlan } from "./typst"
import { nodePrefix, type NodeId } from "@/lib/node"
import { downloadTicketSchema } from "@/media/schema"
import { INVALID_MESSAGE_CLOSE, openSocket, type Socket } from "@/transport/socket"

const PROTOCOL = "caudra.workbench"
const BAD_FRAME = "The server sent an invalid workbench event"
/** How many paths the server checks for an upload in one request. */
const UPLOAD_CHECK_LIMIT = 10_000
/** The `read` reply header that says whether the file holds binary bytes. */
export const BINARY_HEADER = "x-caudra-binary"

/** The reason a merge refused with 409 gives when it stopped on conflicts. */
export const MERGE_CONFLICTS = "conflicts"

const CONFLICT = 409
const NO_ROUTE: ReadonlySet<number> = new Set([404, 405])
export const REPLACE_UNSUPPORTED = "Something is in the way there. Update Caudra on this machine to replace it."
export const COPY_UNSUPPORTED = "Update Caudra on this machine to copy files."

export class WorkbenchError extends Error {
  readonly status: number
  /** The refusal's JSON body, for a caller that needs more than its message. */
  readonly body: unknown
  constructor(status: number, message: string, body?: unknown) { super(message); this.status = status; this.body = body }
  /** The refusal's reason, when its body names one. */
  get reason(): string | undefined {
    const parsed = errorSchema.safeParse(this.body)
    return parsed.success ? parsed.data.reason : undefined
  }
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
  fetch?: (path: string, init?: RequestInit) => Promise<Response>
  /** The sessions the hub's own node says made `commits`, for a worktree a
   * terminal on the hub's machine serves: it names only the sessions it has
   * open, and the hub reads the same store. */
  originsFrom?: (commits: string[]) => Promise<CommitOrigins>
}
type ReadOptions = { etag?: string; range?: string; signal?: AbortSignal }
/** A diff with the ETag that names it, which a later read sends to skip an unchanged reply. */
export type CachedDiff = { value: FileDiff; etag: string }

export function workbenchClient(id: string, options: Options) {
  const prefix = `${nodePrefix(options.node)}/worktrees/${encodeURIComponent(id)}/`
  const fetch = options.fetch ?? globalThis.fetch.bind(globalThis)
  const path = (suffix: string, query: Record<string, string | number | boolean | undefined> = {}) => {
    const parameters = new URLSearchParams()
    for (const [name, value] of Object.entries(query)) if (value !== undefined) parameters.set(name, String(value))
    const encoded = parameters.toString()
    return `${prefix}${suffix}${encoded ? `?${encoded}` : ""}`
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
  /** A server that predates copies has no route for one, which it refuses without a body, and one that
   * predates replacing refuses it as it refuses any entry in the way. */
  const transfer = (suffix: "rename" | "copy", from: string, to: string, replace: boolean) => post(suffix, { from, to, replace }).catch((error: unknown) => {
    if (!(error instanceof WorkbenchError)) throw error
    if (replace && error.status === CONFLICT) throw new WorkbenchError(error.status, REPLACE_UNSUPPORTED, error.body)
    if (suffix === "copy" && error.body === undefined && NO_ROUTE.has(error.status)) throw new WorkbenchError(error.status, COPY_UNSUPPORTED)
    throw error
  })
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
    /** Whether the hub's own node fills in the sessions that made commits. */
    originsFromHub: originsFrom !== undefined,
    templates: (base: string, locations: { files: string[]; directories: string[]; preferred: string | null }) => get(z.object({ items: z.array(z.object({ name: z.string(), path: z.string(), body: z.string() })) }), "change-request-templates", { base, files: JSON.stringify(locations.files), directories: JSON.stringify(locations.directories), preferred: locations.preferred ?? undefined }),
    async publish(body: { https_url: string; ssh_url: string | null; remote: string }) {
      return z.object({ remote: z.string(), pushed: z.boolean(), output: z.string() }).parse(await (await post("git/publish", body)).json())
    },
    tree: (filePath = "") => get(treeSchema, "tree", { path: filePath }),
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
    compare: ({ direct, files_only, ...query }: CompareQuery) => get(compareSchema, "git/compare", { ...query, direct: direct || undefined, files_only: files_only || undefined }),
    /** How merging commit `head` into commit `base` goes, or `checking` while the server still works it out. */
    mergeability: (base: string, head: string) => get(mergeabilitySchema, "git/mergeability", { base, head }),
    compareConflict: (query: MergePreviewQuery) => get(conflictSchema, "git/compare/conflict", query),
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
    /** What changed in the drawing or workbook of the diff `query` names, one line per change. */
    summary: (query: DiffQuery) => get(summarySchema, "git/summary", { ...query }),
    conflict: (filePath: string) => get(conflictSchema, "git/conflict", { path: filePath }),
    async resolve(resolution: ResolveRequest) { await post("git/resolve", resolution) },
    async read(filePath: string, readOptions: ReadOptions = {}): Promise<FileRead> {
      const headers = new Headers()
      if (readOptions.etag) headers.set("If-None-Match", readOptions.etag)
      if (readOptions.range) headers.set("Range", readOptions.range)
      const response = await request(path("read", { path: filePath }), { headers, signal: readOptions.signal })
      const hash = hashSchema.parse({ hash: response.headers.get("x-caudra-content-hash") }).hash
      if (response.status === 304) return { status: 304, hash }
      const status = z.union([z.literal(200), z.literal(206)]).parse(response.status)
      return { status, hash, etag: response.headers.get("etag") ?? "", binary: response.headers.get(BINARY_HEADER) === "true", contentType: response.headers.get("content-type") ?? "application/octet-stream", contentRange: response.headers.get("content-range"), bytes: await response.arrayBuffer() }
    },
    /** Where `read` fetches `filePath` from, for a reader that asks for its own ranges through `send`. */
    readUrl: (filePath: string) => path("read", { path: filePath }),
    /** The type, length and version of the PDF, audio or video file `filePath` names, which a
     * viewer streams at that version from `previewUrl`. */
    async probe(filePath: string): Promise<Stream> {
      const { headers } = await request(path("preview", { path: filePath }), { method: "HEAD" })
      return streamSchema.parse({ contentType: headers.get("content-type"), bytes: headers.get("content-length"), version: headers.get("etag") })
    },
    /** Where a viewer reads `filePath` in ranges through `send`, refused with 412 once the file has
     * left `version`. */
    previewUrl: (filePath: string, version: string) => path("preview", { path: filePath, [VERSION_FIELD]: version }),
    /** The SHA-256 of `filePath` at `version`, refused with 412 once the file has left it. */
    hash: (filePath: string, version: string) => get(versionHashSchema, "hash", { path: filePath, [VERSION_FIELD]: version }),
    /** The `.typ` file `filePath` compiled to a PDF for a preview, which the server never writes.
     * Aborting `signal` stops the compile. */
    /** `viewer` names the view asking: a preview stops only the one before it from that view. */
    async typst(filePath: string, viewer: string, signal?: AbortSignal) {
      const response = await request(path("typst", { path: filePath, viewer }), { signal })
      return typstReply(new Uint8Array(await response.arrayBuffer()), response.headers.get(TYPST_HEAD_HEADER))
    },
    /** The Typst templates a document here can start from: the builtin ones, then the user's and
     * the project's, which replace one of the same name. */
    typstTemplates: async () => (await get(typstTemplatesSchema, "typst/templates")).templates,
    /** What starting the Typst document `filePath` from `template` would write. */
    typstPlan: (filePath: string, template: string) => get(typstPlanSchema, "typst/plan", { path: filePath, template }),
    /** Starts the Typst document `filePath` from `template`, refused with 409 when one of its files
     * is already there, and with the reason `plan_changed` when the template no longer plans what
     * `seen` holds. */
    async typstNew(filePath: string, template: string, seen: TypstPlan) {
      return typstCreatedSchema.parse(await (await post("typst/new", { path: filePath, template, ...seen })).json())
    },
    /** A request on this worktree's node as this device, which throws the server's refusal. */
    send: request,
    url: path,
    async write(path: string, contents: string, expected_hash: string) {
      return hashSchema.parse(await (await post("write", { path, contents, expected_hash })).json())
    },
    /** Writes `bytes` to `path` over the file whose hash is `expected_hash`, or, with null, as a
     * new file and the folders above it, refused with 409 when something is there. */
    async writeBytes(filePath: string, bytes: BodyInit, expected_hash: string | null) {
      const url = path("write-bytes", { path: filePath, expected_hash: expected_hash ?? undefined })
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
    /** Moves an entry with its notes, over one already at `to` only with `replace`. */
    async rename(from: string, to: string, replace = false) { await transfer("rename", from, to, replace) },
    /** Copies an entry with its notes, over one already at `to` only with `replace`. */
    async copy(from: string, to: string, replace = false) { await transfer("copy", from, to, replace) },
    /** A link that downloads the file `path` names, or the folder as a zip archive. */
    async downloadTicket(path: string) {
      return downloadTicketSchema.parse(await (await post("download-ticket", { path })).json())
    },
    async delete(path: string) { await post("delete", { path }) },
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
    /** Refused with 409 and reason {@link MERGE_CONFLICTS} when the merge stopped on conflicts it left to resolve. */
    merge: (request: MergeRequest) => command("merge", request),
    /** Aborts `expected`, the merge, cherry-pick, revert or rebase that stopped partway; refused with 409 when another is under way. */
    abort: (expected: GitOperation) => command("abort", { expected }),
    stash: (request: StashRequest = {}) => command("stash", request),
    stashApply: (entry: StashEntry) => command("stash/apply", entry),
    stashPop: (entry: StashEntry) => command("stash/pop", entry),
    stashDrop: (entry: StashEntry) => command("stash/drop", entry),
    async connect(kind: "watch" | "search", onEvent: (event: WorkbenchEvent) => void, origin: string) {
      const { ticket } = ticketSchema.parse(await (await post(`${kind}/ticket`)).json())
      const url = new URL(path(`${kind}/connect`), origin)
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
