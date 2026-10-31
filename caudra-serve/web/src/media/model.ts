import type { ContentBlock } from "@agentclientprotocol/sdk"
import { z } from "zod"

import { toolOutputSchema, type ToolOutput } from "@/acp/structured"
import type { ChatItem } from "@/chat/types"
import { documentSchema, mediaHashSchema, storedMediaSchema, type StoredMedia } from "./schema"

export type StoredSource = StoredMedia & { type: "media" }
export type ImageSource =
  | StoredSource
  | { type: "base64"; data: string; media_type: string }
  | { type: "file"; path: string }
export type ImageMedia = { kind: "image"; title: string; source: ImageSource }
export type PdfMedia = { kind: "pdf"; title: string; source: StoredSource | null; pages: number }
export type HtmlMedia = { kind: "html"; title: string; source: StoredSource }
export type MediaItem = ImageMedia | PdfMedia | HtmlMedia
const mediaMetaSchema = z.object({
  caudra: z.object({ media: z.unknown().optional(), documents: z.unknown().optional() })
})

export function mediaKey(item: MediaItem): string {
  const source = item.source
  if (!source) return item.title
  switch (source.type) {
    case "media":
      return source.sha256
    case "file":
      return source.path
    case "base64":
      return source.data
  }
}

export function outputMedia(output: ToolOutput, depth = 0): MediaItem[] {
  if (depth > 8) return []
  if ("Image" in output)
    return [{ kind: "image", title: output.Image.text || "Image", source: output.Image.source }]
  if ("SavedImage" in output) {
    const { media, path, text } = output.SavedImage
    return [
      {
        kind: "image",
        title: text || path,
        source: media ? { type: "media", ...media } : { type: "file", path }
      }
    ]
  }
  if ("HtmlRender" in output)
    return [
      {
        kind: "html",
        title: output.HtmlRender.title || "HTML preview",
        source: { type: "media", ...output.HtmlRender.media }
      }
    ]
  const children =
    "Code" in output
      ? output.Code.calls?.map((call) => call.hosted?.output)
      : "Batch" in output
        ? output.Batch.entries.map((entry) => entry.output)
        : []
  return (children ?? []).flatMap((value) => {
    const parsed = toolOutputSchema.safeParse(value)
    return parsed.success ? outputMedia(parsed.data, depth + 1) : []
  })
}

export function documentMedia(value: unknown): PdfMedia[] {
  const parsed = z.array(documentSchema).safeParse(value)
  return parsed.success
    ? parsed.data.map((doc) => ({
        kind: "pdf",
        title: doc.filename || "PDF document",
        source: doc.stored ? { type: "media", ...doc.stored } : null,
        pages: doc.page_count
      }))
    : []
}

export function promptMedia(block: ContentBlock, meta?: unknown): MediaItem[] {
  const metadata = mediaMetaSchema.safeParse(block._meta).data?.caudra
  const documents = documentMedia(
    metadata?.documents ?? mediaMetaSchema.safeParse(meta).data?.caudra.documents
  )
  if (block.type !== "image") return documents
  const stored = storedMediaSchema.safeParse(metadata?.media)
  if (stored.success)
    return [
      { kind: "image", title: "Attached image", source: { type: "media", ...stored.data } },
      ...documents
    ]
  return block.data
    ? [
        {
          kind: "image",
          title: "Attached image",
          source: { type: "base64", data: block.data, media_type: block.mimeType }
        },
        ...documents
      ]
    : documents
}

export function sessionMedia(items: ChatItem[]): MediaItem[] {
  const unique = new Map<string, MediaItem>()
  for (const item of items) {
    const media =
      item.type === "message"
        ? (item.media ?? [])
        : item.type === "tool"
          ? [
              ...(item.call.structured?.output && !("deferred" in item.call.structured.output)
                ? outputMedia(item.call.structured.output)
                : []),
              ...documentMedia(item.call.structured?.documents)
            ]
          : []
    for (const entry of media) unique.set(mediaKey(entry), entry)
  }
  return [...unique.values()]
}

export function previewLink(pathname: string, hash: string): string {
  return `${pathname}?${new URLSearchParams({ panel: "preview", media: mediaHashSchema.parse(hash) })}`
}

export function worktreeImageUrl(
  path: string,
  tree: { id: string; root: string } | null
): string | null {
  if (!tree) return null
  const relative = path.startsWith(`${tree.root}/`) ? path.slice(tree.root.length + 1) : path
  if (
    relative.startsWith("/") ||
    relative.includes("\\") ||
    relative.split("/").some((part) => part === "..")
  )
    return null
  return `/api/worktrees/${encodeURIComponent(tree.id)}/read?${new URLSearchParams({ path: relative })}`
}
