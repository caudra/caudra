import { z } from "zod"
import { NODE_ID_SOURCE, nodePrefix, type NodeId } from "@/lib/node"

const MEDIA = "media\\/[0-9a-f]{64}\\/"
/** A worktree's routes, or those of a Caudra directory, whose id joins its parts with `.`. */
const WORKTREE_FILE = "worktrees\\/[A-Za-z0-9_.-]+\\/"
const FILE_QUERY = "\\?path=[^&#]+&"
/** The version of a worktree file a play ticket plays alone, when it names one. */
const VERSION_QUERY = "(v=[a-f0-9]{32}&)?"
/** A worktree path a download names, which is empty for the whole worktree. */
const DOWNLOAD_QUERY = "\\?path=[^&#]*&"
/** The unguessable path segment that alone grants a frame a worktree page and what it loads. */
const PAGE_CAPABILITY = "[A-Za-z0-9_-]{22,128}"
/** The instance a page's path names, or `_` for the node's own. */
const PAGE_INSTANCE = "[A-Za-z0-9_%+.-]+"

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
const renderFields = {
  media: storedMediaSchema,
  title: z.string().nullable(),
  bytes: count,
  display: z.enum(["inline", "artifact"]).optional(),
}
export const htmlRenderSchema = z.strictObject(renderFields).refine((page) => page.bytes === page.media.bytes, "HTML byte counts must agree")
export const svgRenderSchema = z.strictObject({
  ...renderFields,
  view_box: z.tuple([z.number(), z.number(), z.number().positive(), z.number().positive()]),
}).refine((svg) => svg.bytes === svg.media.bytes, "SVG byte counts must agree")
/** A changed cell's `before` is what was typed into it and its value as its format showed it, absent
 * when the cell was empty. */
const sheetCellSchema = z.strictObject({
  sheet: z.string(), cell: z.string(), kind: z.enum(["content", "value", "format"]), input: z.string(),
  value: z.union([z.number(), z.string(), z.boolean()]).nullable(), error: z.string().optional(),
  before: z.strictObject({ input: z.string(), shown: z.string() }).optional(),
})
/** The top left of one sheet as its cells show, in a range such as `A1:H20`. */
const sheetPreviewSchema = z.strictObject({ sheet: z.string(), range: z.string(), rows: z.array(z.array(z.string())) })
/** What a `sheet` call did to a workbook: `media.sha256` is the version it left or read,
 * `before_media.sha256` the version an edit started from, `step` the call's place in the order
 * the calls of its snippet left their versions, `follows` the step of the earlier call whose
 * version the call compared the file with, and `tells` whether `text` tells what the other side
 * changed. */
export const sheetOutputSchema = z.strictObject({
  action: z.enum(["create", "open", "write", "set", "format", "read"]), path: z.string(), media: storedMediaSchema,
  before_media: storedMediaSchema.optional(), step: count.optional(), follows: count.optional(), sheets: z.array(z.string()), changed: z.array(sheetCellSchema).optional(),
  more: count.optional(), refused: z.array(sheetCellSchema).optional(), more_refused: count.optional(), copied_from: z.string().optional(),
  preview: sheetPreviewSchema.optional(), text: z.string(), tells: z.boolean().optional(),
})
/** What a `drawing` call did to an `.excalidraw` file: `media.sha256` is the version it left or read,
 * `before_media.sha256` the version an edit that changed the file started from, `added`, `updated`
 * and `removed` name elements by id, `more` counts ids beyond those, and `camera` is the view a
 * `cameraUpdate` asked for, which the file never holds. */
export const drawingOutputSchema = z.strictObject({
  action: z.enum(["create", "read", "add", "update", "delete", "slides"]), path: z.string(), media: storedMediaSchema, before_media: storedMediaSchema.optional(),
  added: z.array(z.string()).optional(), updated: z.array(z.string()).optional(), removed: z.array(z.string()).optional(),
  more: count.optional(), camera: z.strictObject({ x: z.number(), y: z.number(), width: z.number(), height: z.number() }).optional(),
  text: z.string(),
})
export const graphOutputSchema = z.strictObject({
  action: z.enum(["create", "open", "schema", "get", "find", "neighbors", "paths", "evidence", "claims", "facts", "query", "resolve", "queue", "patch", "propose", "review", "validate", "diff"]),
  path: z.string(), media: storedMediaSchema.optional(), before_media: storedMediaSchema.optional(),
  size: z.strictObject({ nodes: count, links: count, claims: count }).optional(),
  changes: z.strictObject({ changed: count, added: count, removed: count, manifest: count }).optional(),
  review: z.strictObject({ proposed: count, reviewed: count, suggested: count, unchanged: count, waiting: count }).optional(),
  problems: z.array(z.string()).optional(), more_problems: count.optional(),
  text: z.string(),
})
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
  url: z.string().regex(ticketUrl(`(${MEDIA}play\\?|${WORKTREE_FILE}play${FILE_QUERY}${VERSION_QUERY})`)),
  expiresAt: z.iso.datetime(),
})
export const downloadTicketSchema = z.strictObject({
  url: z.string().regex(ticketUrl(`${WORKTREE_FILE}download${DOWNLOAD_QUERY}`)),
  expiresAt: z.iso.datetime(),
})
export const svgFrameTicketSchema = z.strictObject({
  url: z.string().regex(ticketUrl(`(${MEDIA}svg-frame\\?|${WORKTREE_FILE}svg-frame${FILE_QUERY})`)),
})
export const pageCapabilitySchema = z.string().regex(new RegExp(`^${PAGE_CAPABILITY}$`))
export const remoteContentSchema = z.strictObject({ allowed: z.boolean(), remembered: z.boolean() })
/** A worktree page the server minted: the frame address that serves it, whose path holds the
 * capability, and whether the page may load remote content. */
export const pageReplySchema = z
  .strictObject({
    url: z.string().regex(new RegExp(`^\\/f\\/${NODE_ID_SOURCE}\\/${WORKTREE_FILE}page\\/${PAGE_CAPABILITY}\\/${PAGE_INSTANCE}\\/[^?#]*$`)),
    capability: pageCapabilitySchema,
    remote: remoteContentSchema,
  })
  .refine((page) => page.url.includes(`/page/${page.capability}/`), "The page address must hold its capability")
export const rememberedRemoteSchema = z.strictObject({ remembered: z.boolean() })

export function mediaUrl(hash: string, node?: NodeId): string {
  return `${nodePrefix(node)}/media/${mediaHashSchema.parse(hash)}`
}

export function frameTicketUrl(hash: string, node?: NodeId): string {
  return `${mediaUrl(hash, node)}/frame-ticket`
}

export type StoredMedia = z.infer<typeof storedMediaSchema>
export type HtmlRender = z.infer<typeof htmlRenderSchema>
export type SvgRender = z.infer<typeof svgRenderSchema>
export type SheetPreview = z.infer<typeof sheetPreviewSchema>
export type SheetCell = z.infer<typeof sheetCellSchema>
export type SheetOutput = z.infer<typeof sheetOutputSchema>
export type DrawingOutput = z.infer<typeof drawingOutputSchema>
export type GraphOutput = z.infer<typeof graphOutputSchema>
export type DrawingCamera = NonNullable<DrawingOutput["camera"]>
export type PageReply = z.infer<typeof pageReplySchema>
export type RemoteContent = z.infer<typeof remoteContentSchema>
