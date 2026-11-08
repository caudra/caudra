import { z } from "zod"

export const CHANGES_FEATURE = "session/changes"
export const SESSION_CHANGES = "_caudra/session/changes"
export const SESSION_CHANGES_DIFF = "_caudra/session/changes/diff"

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
  mayMissEdits: z.boolean()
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
export const changeDiffSchema = z.object({
  source: z.string(),
  path: z.string(),
  kind: kindSchema,
  patches: z.array(z.string()),
  truncated: z.boolean()
})

export type FileChange = z.infer<typeof fileChangeSchema>
export type TurnChanges = z.infer<typeof turnChangesSchema>
export type ChangesRequest = Omit<z.infer<typeof changesRequestSchema>, "sessionId">
export type ChangesPage = z.infer<typeof changesPageSchema>
export type ChangeDiff = z.infer<typeof changeDiffSchema>
