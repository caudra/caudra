import { z } from "zod"
import { SELF_PREFIX } from "@/lib/node"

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
  url: z.string().regex(/^\/api\/n\/self\/media\/[0-9a-f]{64}\/frame\?ticket=[A-Za-z0-9_-]{43}$/),
})
export const playTicketSchema = z.strictObject({
  url: z
    .string()
    .regex(
      /^\/api\/n\/self\/(media\/[0-9a-f]{64}\/play\?|worktrees\/[A-Za-z0-9_-]+\/play\?path=[^&#]+(&include_ignored=true)?&)ticket=[A-Za-z0-9_-]{43}$/
    ),
  expiresAt: z.iso.datetime(),
})
export const svgFrameTicketSchema = z.strictObject({
  url: z
    .string()
    .regex(
      /^\/api\/n\/self\/(media\/[0-9a-f]{64}\/svg-frame\?|worktrees\/[A-Za-z0-9_-]+\/svg-frame\?path=[^&#]+(&include_ignored=true)?&)ticket=[A-Za-z0-9_-]{43}$/
    ),
})

export function mediaUrl(hash: string): string {
  return `${SELF_PREFIX}/media/${mediaHashSchema.parse(hash)}`
}

export function frameTicketUrl(hash: string): string {
  return `${mediaUrl(hash)}/frame-ticket`
}

export type StoredMedia = z.infer<typeof storedMediaSchema>
export type HtmlRender = z.infer<typeof htmlRenderSchema>
