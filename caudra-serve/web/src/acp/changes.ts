import { z } from "zod"

import { diffStructureSchema } from "@/workbench/schema"

export const CHANGES_FEATURE = "session/changes"
export const SESSION_CHANGES = "_caudra/session/changes"
export const SESSION_CHANGES_DIFF = "_caudra/session/changes/diff"
export const DIFF_FEATURE = "diff"
export const DIFF = "_caudra/diff"

const kindSchema = z.enum(["added", "modified", "deleted"])
export const fileChangeSchema = z.object({
  path: z.string(),
  kind: kindSchema,
  additions: z.number().int().nonnegative(),
  deletions: z.number().int().nonnegative()
})
export const turnChangesSchema = z.object({
  messageId: z.string(),
  files: z.array(fileChangeSchema),
  omittedFiles: z.number().int().nonnegative(),
  mayMissEdits: z.boolean(),
  unreportedBy: z.array(z.object({ tool: z.string(), count: z.number().int().positive() })).optional()
})
export const changesRequestSchema = z.object({
  sessionId: z.string(),
  cursor: z.string().optional(),
  messageId: z.string().optional()
})
export const changesPageSchema = z.object({
  source: z.string(),
  turns: z.array(turnChangesSchema),
  nextCursor: z.string().optional()
})
const runs = z.array(z.tuple([z.number().int().positive(), z.number().int().positive()]))
/** One file's change as the server diffed it. Coordinates are documented once, in
 * `caudra-diff/src/wire.rs`. */
export const changeViewSchema = z.object({
  before: z.string(),
  after: z.string(),
  structure: diffStructureSchema,
  excerpt: z.object({ old: runs, new: runs }).optional()
})
export const changeDiffSchema = z.object({
  source: z.string(),
  path: z.string(),
  kind: kindSchema,
  edits: z.array(
    z.discriminatedUnion("type", [
      changeViewSchema.extend({ type: z.literal("shown") }),
      z.object({ type: z.literal("tooLarge") })
    ])
  ),
  truncated: z.boolean()
})

export type FileChange = z.infer<typeof fileChangeSchema>
export type TurnChanges = z.infer<typeof turnChangesSchema>
export type ChangesRequest = Omit<z.infer<typeof changesRequestSchema>, "sessionId">
export type ChangesPage = z.infer<typeof changesPageSchema>
export type ChangeDiff = z.infer<typeof changeDiffSchema>
export type ChangeView = z.infer<typeof changeViewSchema>
/** One edit a client holds: both texts, or the patch that is all its call reported. */
export type EditRequest = { path: string; before: string; after: string } | { patch: string }
