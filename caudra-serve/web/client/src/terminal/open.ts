import { z } from "zod"

const position = z.number().int().positive().nullable()

/** A file a program in a terminal asked the page to open, as the server
 * resolved it: in a worktree, at a path relative to its root. */
export const openTargetSchema = z.object({
  worktree: z.string().min(1),
  root: z.string().min(1),
  branch: z.string().nullable(),
  /** Outside every listed worktree, served only while the machine runs
   * terminals. */
  loose: z.boolean(),
  path: z.string().min(1),
  line: position,
  column: position,
})

export type OpenTarget = z.infer<typeof openTargetSchema>

/** Why a file a program asked for does not open. */
export const openRefusedSchema = z.object({ path: z.string(), reason: z.string() })

export type OpenRefused = z.infer<typeof openRefusedSchema>

/** What the server answers for a file clicked in a terminal's output, as
 * the notice a terminal's socket sends. */
export const openNoticeSchema = z.union([z.object({ open: openTargetSchema }), z.object({ openRefused: openRefusedSchema })])

export type OpenNotice = z.infer<typeof openNoticeSchema>

export function refusedText({ path, reason }: OpenRefused): string {
  return `${path} did not open: ${reason}`
}
