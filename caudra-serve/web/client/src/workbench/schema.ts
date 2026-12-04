import { z } from "zod"

const natural = z.number().int().nonnegative()
const hash = z.string().regex(/^[a-f0-9]{64}$/)
const version = z.string().regex(/^[a-f0-9]{32}$/)

/** The query field naming the version of a file that a preview streams, a hash is read at, or a
 * play ticket plays. */
export const VERSION_FIELD = "v"
/** A file's version as a preview's entity tag names it. */
export const taggedVersionSchema = z.string().regex(/^".*"$/).transform(tag => tag.slice(1, -1)).pipe(version)
/** What the `HEAD` of a preview says of the PDF, audio or video file a viewer streams from it. */
export const streamSchema = z.strictObject({
  contentType: z.string().min(1),
  bytes: z.string().regex(/^\d+$/).transform(Number),
  version: taggedVersionSchema,
})
/** A file's SHA-256 and length at a version. */
export const versionHashSchema = z.strictObject({ version, bytes: natural, sha256: hash })

export const treeSchema = z.strictObject({
  entries: z.array(z.strictObject({
    path: z.string(), kind: z.enum(["file", "directory", "unknown"]), symlink: z.boolean(), bytes: natural,
    modified_ms: natural.nullable().optional(), ignored: z.boolean(),
  })),
  truncated: z.boolean(),
})
export const CAUDRA_KINDS = ["config", "plans", "memories", "scratch", "downloads"] as const
/** The Caudra folder of a project's browser downloads, which the server never writes. */
export const READ_ONLY_KIND = "downloads"
export const caudraMountsSchema = z.strictObject({
  mounts: z.array(z.strictObject({ kind: z.enum(CAUDRA_KINDS), id: z.string(), root: z.string() })),
})
export const hashSchema = z.strictObject({ hash })
export const quickOpenSchema = z.array(z.string())
const statusLetter = z.enum(["M", "A", "D", "R", "U", "!"])
/** `repository` marks another repository inside this one, which git lists as one entry. */
const statusEntry = z.strictObject({ path: z.string(), from: z.string().optional(), status: statusLetter, repository: z.literal(true).optional() })
export const statusSchema = z.strictObject({
  branch: z.string().nullable(),
  remote: z.object({ host: z.string(), path: z.string() }).nullable().optional(),
  conflicts: z.array(statusEntry),
  staged: z.array(statusEntry),
  unstaged: z.array(statusEntry),
  untracked: z.array(statusEntry),
  truncated: z.boolean(),
  /** The merge, cherry-pick, revert or rebase that stopped partway, absent on older nodes. */
  operation: z.enum(["merge", "cherry_pick", "revert", "rebase"]).nullable().default(null),
})
const commitFields = {
  id: z.string(), summary: z.string(), body: z.string().nullable(),
  author: z.string(), email: z.string(), committed: z.number().int(), parents: z.array(z.string()),
}
export const commitSchema = z.strictObject(commitFields)
const refSchema = z.strictObject({ kind: z.enum(["head", "branch", "remote", "tag"]), name: z.string() })
const laneColor = z.union([z.enum(["current", "remote", "base"]), z.strictObject({ palette: natural })])
const lane = z.strictObject({ id: z.string(), color: laneColor, remote_only: z.boolean().optional() })
const upstreamSchema = z.strictObject({
  name: z.string(), tip: z.string().nullable(), ahead: natural, behind: natural, merge_base: z.string().nullable(),
})
const originSchema = z.strictObject({ session: z.string(), title: z.string(), cwd: z.string() })
export const originsSchema = z.strictObject({ origins: z.record(z.string(), originSchema) })
export const graphSchema = z.strictObject({
  commits: z.array(z.strictObject({ ...commitFields, refs: z.array(refSchema), boundary: z.boolean(), remote_only: z.boolean().default(false) })),
  origins: z.record(z.string(), originSchema).default({}),
  next: natural.nullable(),
  head: z.string().nullable(),
  shallow: z.boolean(),
  layout: z.strictObject({
    rows: z.array(z.strictObject({
      id: z.string().nullable(), kind: z.enum(["node", "merge", "head", "incoming", "outgoing"]),
      column: natural, color: laneColor, input: z.array(lane), output: z.array(lane),
    })),
    max_lanes: natural,
  }),
  upstream: upstreamSchema.nullable(),
})
const refTarget = z.strictObject({ name: z.string(), target: z.string() })
const baseStateSchema = z.discriminatedUnion("state", [
  z.strictObject({ state: z.literal("merged") }),
  z.strictObject({ state: z.literal("unmerged"), ahead: natural }),
  z.strictObject({ state: z.literal("orphaned") }),
])
const branchStatesSchema = z.strictObject({
  default: refTarget.nullable(),
  branches: z.array(z.strictObject({
    name: z.string(), kind: z.enum(["branch", "remote"]),
    upstream: z.strictObject({ name: z.string(), ahead: natural, behind: natural }).nullable(),
    base: baseStateSchema.nullable(),
  })),
})
export const refsSchema = z.strictObject({
  branches: z.array(refTarget), remotes: z.array(refTarget), tags: z.array(refTarget),
  current: z.string().nullable(), upstream: upstreamSchema.nullable(), remote_names: z.array(z.string()),
  branch_states: branchStatesSchema.default({ default: null, branches: [] }),
  fetched_at: natural.nullable().default(null),
})
const changedFiles = {
  files: z.array(z.strictObject({
    path: z.string(), from: z.string().optional(), status: statusLetter, stats: z.strictObject({ additions: natural, deletions: natural }).nullable(),
  })),
  truncated: z.boolean(),
  total: natural,
}
export const commitDetailSchema = z.strictObject({ ...commitFields, refs: z.array(refSchema), ...changedFiles, web_url: z.string().nullable(), boundary: z.boolean(), origin: originSchema.nullable().default(null) })
export const rangeSchema = z.strictObject(changedFiles)
const resolvedSide = z.strictObject({ id: z.string(), name: z.string(), kind: z.enum(["head", "branch", "remote", "tag", "commit"]) })
/** A side that is null is the working tree. `old_id` names the commit the files read against. */
export const compareSchema = z.strictObject({
  base: resolvedSide.nullable(), head: resolvedSide.nullable(), merge_base: z.string().nullable(), no_merge_base: z.boolean(), ahead: natural.nullable(), behind: natural.nullable(),
  commits: z.array(commitSchema), commits_truncated: z.boolean(), old_id: z.string().nullable(), ...changedFiles,
})
const MERGE_CONFLICT_KINDS = ["content", "add_add", "modify_delete", "delete_modify", "rename", "binary", "type"] as const
export const mergeabilitySchema = z.discriminatedUnion("state", [
  z.strictObject({ state: z.enum(["up_to_date", "fast_forward", "unrelated", "clean", "checking"]) }),
  z.strictObject({
    state: z.literal("conflicts"),
    files: z.array(z.strictObject({ path: z.string(), from: z.string().optional(), kind: z.enum(MERGE_CONFLICT_KINDS) })),
    truncated: z.boolean(),
  }),
])
export const stashesSchema = z.strictObject({
  stashes: z.array(z.strictObject({
    index: natural, id: z.string(), message: z.string(), branch: z.string().nullable(), committed: z.number().int(),
  })),
})
const span = z.union([z.tuple([natural, natural, z.enum(["c", "w"])]), z.tuple([natural, natural, z.literal("m"), natural])])
const spans = z.array(span)
const extent = z.tuple([natural, natural])
const row = z.union([
  z.tuple([z.literal("="), natural, natural]),
  z.tuple([z.literal("~"), natural, natural, spans, spans]),
  z.tuple([z.enum(["-", "+"]), natural, spans]),
])
/** Coordinates are documented once, in `caudra-diff/src/wire.rs`. */
export const diffStructureSchema = z.strictObject({
  version: z.literal(1), engine: z.string(), badge: z.string().optional(),
  stat: z.strictObject({ added: natural, removed: natural }), old_hash: hash, new_hash: hash,
  moves: z.array(z.strictObject({ id: natural, before: extent, after: extent })),
  hunks: z.array(z.strictObject({
    before_start: natural, after_start: natural, kind: z.enum(["Whitespace", "Formatting", "Moved", "Rewritten", "Edited"]),
    scope: z.string().optional(), folds: z.array(extent), rows: z.array(row),
  })),
})
const binarySide = z.strictObject({ size: natural, kind: z.string(), hash }).nullable()
/** A binary file's sides, null where the target has no file. */
export const binarySidesSchema = z.strictObject({ old: binarySide, new: binarySide, first_difference: natural.nullable() })
export const diffSchema = z.strictObject({
  path: z.string(), from: z.string().optional(), old: z.string(), new: z.string(), binary: z.boolean(), structure: diffStructureSchema.nullable(),
  sides: binarySidesSchema.optional(),
})
/** A drawing's or a workbook's changes as the agent reads them. Quoted text in it comes from the file. */
export const summarySchema = z.object({ text: z.string() })
const commandFields = { stdout: z.string(), stderr: z.string(), truncated: z.boolean() }
export const commandSchema = z.strictObject(commandFields)
export const undoCommitSchema = z.strictObject({ ...commandFields, commit: commitSchema, pushed: z.boolean() })
export const ticketSchema = z.strictObject({ ticket: z.string().min(1) })
/** `reason` names a refusal a client acts on, such as a merge that stopped on `conflicts`. */
export const errorSchema = z.strictObject({ error: z.string(), reason: z.string().optional() })
/** Which of the paths an upload names hold a file it would replace, and which it can never write. */
export const uploadCheckSchema = z.strictObject({
  existing: z.array(z.string()),
  blocked: z.array(z.strictObject({ path: z.string(), reason: z.string() })),
})
export type UploadCheck = z.infer<typeof uploadCheckSchema>
export const replacePreviewSchema = z.strictObject({
  files: z.array(z.strictObject({ path: z.string(), hash, matches: z.array(z.strictObject({
    line: z.number().int().positive(), column: z.number().int().positive(), before: z.string(), after: z.string(),
  })) })),
  limit: natural, byte_limit: natural, truncated: z.boolean(),
})
export const replaceApplySchema = z.strictObject({
  files: z.array(z.discriminatedUnion("status", [
    z.strictObject({ path: z.string(), status: z.literal("replaced"), hash, count: natural }),
    z.strictObject({ path: z.string(), status: z.literal("stale") }),
    z.strictObject({ path: z.string(), status: z.literal("skipped"), reason: z.enum(["binary", "too_large", "vanished", "ignored", "excluded", "no_matches", "unavailable"]) }),
    z.strictObject({ path: z.string(), status: z.literal("failed"), error: z.string() }),
  ])),
})
const lineRange = z.tuple([natural, natural])
const conflictStages = z.strictObject({ base: z.string().nullable(), current: z.string().nullable(), incoming: z.string().nullable() })
/** Line ranges are 0-based and end-exclusive, over lines that keep their "\n". */
export const conflictSchema = z.strictObject({
  kind: z.enum(["text", "added_by_both", "deleted_by_us", "deleted_by_them", "binary"]),
  labels: z.strictObject({ current: z.string().nullable(), incoming: z.string().nullable(), base: z.string().nullable() }),
  base: z.string().nullable(), current: z.string().nullable(), incoming: z.string().nullable(),
  result: z.string().nullable(), result_hash: z.string().nullable(), stage_ids: conflictStages,
  regions: z.array(z.strictObject({
    kind: z.enum(["unchanged", "ours", "theirs", "same", "conflict"]), base: lineRange, ours: lineRange, theirs: lineRange, result: lineRange,
  })),
  auto_result: z.string().nullable(),
})
export const eventSchema = z.discriminatedUnion("type", [
  z.strictObject({ type: z.literal("ready") }),
  z.strictObject({ type: z.literal("hit"), id: natural, path: z.string(), line: natural, text: z.string(), start: natural, end: natural }),
  z.strictObject({ type: z.literal("done"), id: natural, truncated: z.boolean(), cancelled: z.boolean() }),
  z.strictObject({ type: z.literal("error"), error: z.string() }),
  z.strictObject({ type: z.literal("changes"), sequence: natural, paths: z.array(z.string()), structural: z.boolean(), git: z.boolean(), resync: z.boolean() }),
  z.strictObject({ type: z.literal("git"), status: statusSchema }),
])

export type WorkbenchEvent = z.infer<typeof eventSchema>
export type Stream = z.output<typeof streamSchema>
export type Tree = z.infer<typeof treeSchema>
export type TreeEntry = Tree["entries"][number]
export type CaudraKind = (typeof CAUDRA_KINDS)[number]
export type CaudraMount = z.infer<typeof caudraMountsSchema>["mounts"][number]
export type GitStatus = z.infer<typeof statusSchema>
export type GitOperation = NonNullable<GitStatus["operation"]>
export type GitEntry = GitStatus["staged"][number]
export type FileDiff = z.infer<typeof diffSchema>
export type BinarySides = z.infer<typeof binarySidesSchema>
export type GitGraph = z.infer<typeof graphSchema>
export type GitRefs = z.infer<typeof refsSchema>
export type CommitDetail = z.infer<typeof commitDetailSchema>
/** The session that made a commit, as Caudra recorded it. */
export type CommitOrigin = z.infer<typeof originSchema>
/** The session that made each commit a session made, by commit ID. */
export type CommitOrigins = Record<string, CommitOrigin>
export type RangeFiles = z.infer<typeof rangeSchema>
export type Comparison = z.infer<typeof compareSchema>
export type ResolvedSide = NonNullable<Comparison["base"]>
export type Mergeability = z.infer<typeof mergeabilitySchema>
/** How a merge records what it brings in: `merge` fast-forwards when it can, `squash` stages without committing. */
export type MergeStrategy = "merge" | "no_fast_forward" | "fast_forward_only" | "squash"
/** Merges commit `revision` into the checked-out branch, unless that is no longer `expected_branch` at the full commit id `expected_head`. */
export type MergeRequest = { revision: string; name?: string; expected_branch: string; expected_head: string; strategy: MergeStrategy }
/** Each side a revision spec, the working tree when absent, at a folder when its path is set. With `files_only`, leaves out the commits and how far the sides went apart. */
export type CompareQuery = { base?: string; head?: string; base_path?: string; head_path?: string; direct?: boolean; files_only?: boolean }
/** One file of merging commit `head` into commit `base`, its sides named by the labels. */
export type MergePreviewQuery = { base: string; head: string; path: string; from?: string; base_label?: string; head_label?: string }
export type Stash = z.infer<typeof stashesSchema>["stashes"][number]
/** The tips a graph walks from, as the graph route takes them. */
export const graphSourceSchema = z.discriminatedUnion("source", [
  z.strictObject({ source: z.enum(["auto", "local", "tracked"]) }),
  z.strictObject({ source: z.literal("all"), hide_remotes: z.array(z.string()).optional() }),
  z.strictObject({ source: z.literal("ref"), ref: z.string().min(1) }),
])
export type GraphSource = z.infer<typeof graphSourceSchema>
export type GraphQuery = { offset?: number; limit?: number } & (GraphSource | { source?: undefined })
export type CommitRequest = { message: string; amend?: boolean; all?: boolean }
export type PushRequest = { remote?: string; set_upstream?: boolean; force?: boolean }
export type PullRequest = { remote?: string; rebase?: boolean }
export type FetchRequest = { remote?: string; deepen?: number; unshallow?: boolean; refspec?: string; all?: boolean }
export type TagRequest = { name: string; id: string; message?: string }
export type StashRequest = { message?: string; staged_only?: boolean; include_untracked?: boolean }
export type StashEntry = { index: number; id?: string }
export type SearchRequest = {
  op: "search"
  id: number
  query: string
  regex?: boolean
  case_sensitive?: boolean
  whole_word?: boolean
  include?: string
  exclude?: string
  include_ignored?: boolean
}
export type SearchInput = SearchRequest | { op: "cancel"; id: number }
export type ReplaceRequest = Omit<SearchRequest, "op" | "id"> & { replacement: string }
export type ReplaceApplyRequest = ReplaceRequest & { files: { path: string; expected_hash: string }[] }
export type ReplacePreview = z.infer<typeof replacePreviewSchema>
export type ReplaceApply = z.infer<typeof replaceApplySchema>
export type FileConflict = z.infer<typeof conflictSchema>
export type MergeRegion = FileConflict["regions"][number]
export type ResolveRequest = {
  path: string
  expected: { stage_ids: FileConflict["stage_ids"]; result_hash: string | null }
  stage: boolean
} & ({ contents: string } | { choice: "current" | "incoming" | "delete" })
export type HunkAction = "stage" | "unstage" | "revert"
/** One hunk of the `working` or `staged` diff to move: `[start, count]` of its lines on each side,
 * and the hashes of the sides that diff was read from. */
export type HunkRequest = {
  path: string
  from: string | null
  target: "working" | "staged"
  action: HunkAction
  before: [number, number]
  after: [number, number]
  old_hash: string
  new_hash: string
}
export type DiffTarget = "working" | "staged" | "commit" | "range" | "compare"
export type DiffQuery = {
  path: string
  /** Where a rename moved the file from, which is where its old side is read. */
  from?: string
} & (
  | { target?: "working" | "staged" }
  | { target: "commit"; revision: string }
  | { target: "range"; base: string; revision: string }
  /** Each side a commit id, the working tree when absent. */
  | { target: "compare"; base?: string; revision?: string }
)
