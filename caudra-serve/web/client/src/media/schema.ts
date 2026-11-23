import { z } from "zod"
import { NODE_ID_SOURCE, nodePrefix, type NodeId } from "@/lib/node"
import { instancePath } from "@/nodes/routing"

const MEDIA = "media\\/[0-9a-f]{64}\\/"
const WORKTREE_FILE = "worktrees\\/[A-Za-z0-9_-]+\\/"
const FILE_QUERY = "\\?path=[^&#]+(&include_ignored=true)?&"
/** A worktree path a download names, which is empty for the whole worktree. */
const DOWNLOAD_QUERY = "\\?path=[^&#]*(&include_ignored=true)?&"

/** A ticketed URL of a stored file or a worktree file in any node's frame
 * content. */
function ticketUrl(route: string): RegExp {
  return new RegExp(`^\\/f\\/${NODE_ID_SOURCE}\\/${route}ticket=[A-Za-z0-9_-]{43}(&instance=[A-Za-z0-9_%+.-]+)?$`)
}

const count = z.number().int().nonnegative()
export const mediaHashSchema = z.string().regex(/^[0-9a-f]{64}$/)
export const storedMediaSchema = z.strictObject({
  sha256: mediaHashSchema,
  bytes: count,
  width: count.optional(),
  height: count.optional(),
})
export const htmlRenderSchema = z.strictObject({
  media: storedMediaSchema,
  title: z.string().nullable(),
  bytes: count,
}).refine((page) => page.bytes === page.media.bytes, "HTML byte counts must agree")
export const documentSchema = z.strictObject({
  url: z.string(),
  filename: z.string().optional(),
  page_count: count,
  stored: storedMediaSchema.optional(),
})
export const promptMediaSchema = z.object({ media: storedMediaSchema })
export const frameTicketSchema = z.strictObject({
  url: z.string().regex(ticketUrl(`${MEDIA}frame\\?`)),
})
export const playTicketSchema = z.strictObject({
  url: z.string().regex(ticketUrl(`(${MEDIA}play\\?|${WORKTREE_FILE}play${FILE_QUERY})`)),
  expiresAt: z.iso.datetime(),
})
export const downloadTicketSchema = z.strictObject({
  url: z.string().regex(ticketUrl(`${WORKTREE_FILE}download${DOWNLOAD_QUERY}`)),
  expiresAt: z.iso.datetime(),
})
export const svgFrameTicketSchema = z.strictObject({
  url: z.string().regex(ticketUrl(`(${MEDIA}svg-frame\\?|${WORKTREE_FILE}svg-frame${FILE_QUERY})`)),
})

export function mediaUrl(hash: string, node?: NodeId, instance?: string): string {
  return instancePath(`${nodePrefix(node)}/media/${mediaHashSchema.parse(hash)}`, instance)
}

export function frameTicketUrl(hash: string, node?: NodeId, instance?: string): string {
  return instancePath(`${mediaUrl(hash, node)}/frame-ticket`, instance)
}

export type StoredMedia = z.infer<typeof storedMediaSchema>
export type HtmlRender = z.infer<typeof htmlRenderSchema>
