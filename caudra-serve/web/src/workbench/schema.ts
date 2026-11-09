import { z } from "zod"

const natural = z.number().int().nonnegative()
const hash = z.string().regex(/^[a-f0-9]{64}$/)

export const treeSchema = z.strictObject({
  entries: z.array(z.strictObject({ path: z.string(), kind: z.enum(["file", "directory", "unknown"]), symlink: z.boolean(), bytes: natural })),
  truncated: z.boolean(),
})
export const hashSchema = z.strictObject({ hash })
export const quickOpenSchema = z.array(z.string())
const statusEntry = z.strictObject({ path: z.string(), status: z.enum(["M", "A", "D", "U", "!"]) })
export const statusSchema = z.strictObject({
  branch: z.string().nullable(),
  staged: z.array(statusEntry),
  unstaged: z.array(statusEntry),
  untracked: z.array(statusEntry),
  truncated: z.boolean(),
})
export const logSchema = z.strictObject({
  commits: z.array(z.strictObject({
    id: z.string(), summary: z.string(), body: z.string().nullable(),
    author: z.string(), email: z.string(), committed: z.number().int(), parents: z.array(z.string()),
  })),
  next_offset: natural.nullable(),
})
export const diffSchema = z.strictObject({
  path: z.string(), old: z.string(), new: z.string(), binary: z.boolean(), unified: z.string().nullable(),
})
export const commandSchema = z.strictObject({ stdout: z.string(), stderr: z.string(), truncated: z.boolean() })
export const branchesSchema = z.strictObject({ current: z.string().nullable(), branches: z.array(z.string()) })
export const ticketSchema = z.strictObject({ ticket: z.string().min(1) })
export const errorSchema = z.strictObject({ error: z.string() })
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
export const eventSchema = z.discriminatedUnion("type", [
  z.strictObject({ type: z.literal("ready") }),
  z.strictObject({ type: z.literal("hit"), id: natural, path: z.string(), line: natural, text: z.string(), start: natural, end: natural }),
  z.strictObject({ type: z.literal("done"), id: natural, truncated: z.boolean(), cancelled: z.boolean() }),
  z.strictObject({ type: z.literal("error"), error: z.string() }),
  z.strictObject({ type: z.literal("changes"), sequence: natural, paths: z.array(z.string()), structural: z.boolean(), git: z.boolean(), resync: z.boolean() }),
  z.strictObject({ type: z.literal("git"), status: statusSchema }),
])

export type WorkbenchEvent = z.infer<typeof eventSchema>
export type Tree = z.infer<typeof treeSchema>
export type TreeEntry = Tree["entries"][number]
export type GitStatus = z.infer<typeof statusSchema>
export type GitEntry = GitStatus["staged"][number]
export type FileDiff = z.infer<typeof diffSchema>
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
export type DiffQuery = {
  path: string
  unified?: boolean
} & (
  | { target?: "working" | "staged" }
  | { target: "commit"; revision: string }
  | { target: "branch"; base: string; revision?: string }
)
