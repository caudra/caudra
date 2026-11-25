import type { ContentBlock } from "@agentclientprotocol/sdk"
import { z } from "zod"

import { toolOutputSchema, type ToolOutput } from "@/acp/structured"
import type { ChatItem } from "@/chat/types"
import { documentSchema, mediaHashSchema, storedMediaSchema, type DrawingCamera, type DrawingOutput, type SheetPreview, type StoredMedia } from "./schema"
import { nodePrefix, type NodeId } from "@/lib/node"
import { baseName, resolvePath } from "@/lib/paths"
import { instancePath } from "@/nodes/routing"
import type { DiffTarget } from "@/workbench/schema"

export type StoredSource = StoredMedia & { type: "media"; node?: NodeId; instance?: string }
export type FileSource = {
  type: "file"
  path: string
  worktreeId?: string
  includeIgnored?: boolean
  /** The version of the file a viewer streams, as a probe of it named. Without one a viewer
   * shows the file as it is. */
  version?: string
  node?: NodeId
  instance?: string
}
/** One side of a worktree diff, which the `git/blob` route serves. */
export type RevisionSource = {
  type: "revision"
  worktreeId: string
  path: string
  from?: string
  target: DiffTarget
  revision?: string
  base?: string
  side: "old" | "new"
  node?: NodeId
  instance?: string
}
export type MediaSource = StoredSource | FileSource | RevisionSource
export type ImageSource =
  | StoredSource
  | { type: "base64"; data: string; media_type: string }
  | FileSource
  | RevisionSource
export type ImageMedia = { kind: "image"; title: string; source: ImageSource }
export type PdfMedia = { kind: "pdf"; title: string; source: MediaSource | null; pages: number }
export type HtmlMedia = { kind: "html"; title: string; source: StoredSource }
export type FileMedia = {
  kind: "csv" | "tsv" | "svg" | "markdown" | "audio" | "video"
  title: string
  source: MediaSource
}
/** An `.xlsx` workbook: a worktree file, or a version a `sheet` call stored, which also names the
 * workbook's absolute `path` and the top left of the sheet the call worked on. */
export type SheetMedia = { kind: "sheet"; title: string; source: MediaSource; path?: string; preview?: SheetPreview }
/** An `.excalidraw` drawing: a worktree file, or a version a `drawing` call stored, which also names
 * the drawing's absolute `path` and the area a `cameraUpdate` asked to show. */
export type DrawingMedia = { kind: "drawing"; title: string; source: MediaSource; path?: string; camera?: DrawingCamera }
export type MediaItem = ImageMedia | PdfMedia | HtmlMedia | FileMedia | SheetMedia | DrawingMedia
export type PreviewKind = MediaItem["kind"]
const EXTENSIONS: Record<string, PreviewKind> = {
  csv: "csv",
  tsv: "tsv",
  svg: "svg",
  md: "markdown",
  markdown: "markdown",
  mdx: "markdown",
  mp3: "audio",
  wav: "audio",
  ogg: "audio",
  oga: "audio",
  m4a: "audio",
  flac: "audio",
  aac: "audio",
  opus: "audio",
  mp4: "video",
  webm: "video",
  mov: "video",
  ogv: "video",
  m4v: "video",
  png: "image",
  jpg: "image",
  jpeg: "image",
  gif: "image",
  webp: "image",
  avif: "image",
  bmp: "image",
  pdf: "pdf",
  xlsx: "sheet",
  excalidraw: "drawing"
}
const CONTENT_TYPES: Record<string, PreviewKind> = {
  "text/csv": "csv",
  "text/tab-separated-values": "tsv",
  "image/svg+xml": "svg",
  "text/markdown": "markdown",
  "text/x-markdown": "markdown",
  "application/pdf": "pdf",
  "text/html": "html",
  "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet": "sheet",
  "application/vnd.excalidraw+json": "drawing"
}
/** Where a note on a file points, as the notes file records it. */
export type AnchorType = "image" | "pdf" | "audio" | "video" | "sheet"
/** What the viewers and actions do with one kind of media. */
export interface MediaCapabilities {
  /** What a list names the kind. */
  label: string
  /** The anchor notes on it use, or null while it takes no notes. */
  annotate: AnchorType | null
  /** Whether a viewer edits it in place. */
  edit: boolean
  /** How Attach to chat sends it: as an image, as its text, or not at all. */
  attach: "image" | "text" | null
  /** Whether Save to project writes a stored copy into a worktree. */
  save: boolean
}
export const MEDIA_CAPABILITIES: Readonly<Record<PreviewKind, MediaCapabilities>> = {
  image: { label: "Image", annotate: "image", edit: false, attach: "image", save: true },
  svg: { label: "SVG", annotate: null, edit: false, attach: "text", save: true },
  html: { label: "Page", annotate: null, edit: false, attach: "text", save: true },
  pdf: { label: "PDF", annotate: "pdf", edit: false, attach: null, save: true },
  csv: { label: "CSV", annotate: null, edit: false, attach: "text", save: false },
  tsv: { label: "TSV", annotate: null, edit: false, attach: "text", save: false },
  markdown: { label: "Markdown", annotate: null, edit: false, attach: "text", save: false },
  audio: { label: "Audio", annotate: "audio", edit: false, attach: null, save: true },
  video: { label: "Video", annotate: "video", edit: false, attach: null, save: true },
  sheet: { label: "Spreadsheet", annotate: null, edit: false, attach: "text", save: false },
  drawing: { label: "Drawing", annotate: null, edit: false, attach: "image", save: true }
}
export const HTML_TITLE = "HTML preview"
const NO_MEDIA: readonly MediaItem[] = []
const TOOL_MEDIA = new WeakMap<ChatItem, readonly MediaItem[]>()
const URL_SCHEME = /^[a-z][a-z\d+.-]*:/i
const mediaMetaSchema = z.object({
  caudra: z.object({ media: z.unknown().optional(), documents: z.unknown().optional() })
})

export function previewKind({
  declared,
  filename,
  contentType
}: {
  declared?: PreviewKind
  filename?: string
  contentType?: string | null
}): PreviewKind | null {
  if (declared === "html") return "html"
  const type = contentType?.split(";")[0].trim().toLowerCase()
  const extension = filename?.split(/[?#]/)[0].split(".").at(-1)?.toLowerCase() ?? ""
  if (type && Object.hasOwn(CONTENT_TYPES, type)) return CONTENT_TYPES[type]
  if (type?.startsWith("audio/")) return "audio"
  if (type?.startsWith("video/")) return "video"
  if (type?.startsWith("image/")) return "image"
  if (Object.hasOwn(EXTENSIONS, extension)) return EXTENSIONS[extension]
  return declared ?? null
}

export function fileMedia(
  path: string,
  {
    contentType,
    worktreeId,
    includeIgnored,
    version,
    node,
    instance
  }: Omit<FileSource, "type" | "path"> & { contentType?: string } = {}
): MediaItem | null {
  const kind = previewKind({ filename: path, contentType })
  if (!kind || kind === "html") return null
  const source: FileSource = { type: "file", path, worktreeId, includeIgnored, version, node, instance }
  const title = path.split("/").at(-1) || path
  return kind === "pdf" ? { kind, title, source, pages: 0 } : { kind, title, source }
}

export function mediaKey(item: MediaItem): string {
  const source = item.source
  if (!source) return item.title
  switch (source.type) {
    case "media":
      return `${source.node ?? ""}:${source.instance ?? ""}:${source.sha256}`
    case "file":
      return `${source.version ? `${source.version}:` : ""}${source.node ?? ""}:${source.instance ?? ""}:${source.worktreeId ?? ""}:${source.includeIgnored ?? false}:${source.path}`
    case "revision":
      return `revision:${source.node ?? ""}:${source.instance ?? ""}:${source.worktreeId}:${source.target}:${source.base ?? ""}:${source.revision ?? ""}:${source.from ?? ""}:${source.path}:${source.side}`
    case "base64":
      return source.data
  }
}

export function outputMedia(output: ToolOutput, depth = 0): MediaItem[] {
  if (depth > 8) return []
  if ("Image" in output) {
    const { source, text } = output.Image
    const kind = previewKind({ declared: "image", contentType: source.media_type })
    if (kind === "svg" && source.type === "media") return [{ kind, title: text || "SVG", source }]
    return [{ kind: "image", title: text || "Image", source }]
  }
  if ("WriteCode" in output || "ReadCode" in output) {
    const item = fileMedia("WriteCode" in output ? output.WriteCode.path : output.ReadCode.path)
    return item ? [item] : []
  }
  if ("SavedImage" in output) {
    const { media, path, text } = output.SavedImage
    return [
      {
        kind: previewKind({ filename: path, declared: "image" }) === "svg" ? "svg" : "image",
        title: text || path,
        source: media ? { type: "media", ...media } : { type: "file", path }
      }
    ]
  }
  if ("HtmlRender" in output)
    return [
      {
        kind: "html",
        title: output.HtmlRender.title || HTML_TITLE,
        source: { type: "media", ...output.HtmlRender.media }
      }
    ]
  if ("Sheet" in output) {
    const { path, media, preview } = output.Sheet
    return [{ kind: "sheet", title: baseName(path), source: { type: "media", ...media }, path, preview }]
  }
  if ("Drawing" in output) return [drawingMedia(output.Drawing)]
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

/** The version a `drawing` call read or wrote, as a version of the drawing at its path. */
export function drawingMedia({ path, media, camera }: DrawingOutput): DrawingMedia {
  return { kind: "drawing", title: baseName(path), source: { type: "media", ...media }, path, camera }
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
  if (block.type !== "image" && block.type !== "audio") return documents
  const stored = storedMediaSchema.safeParse(metadata?.media)
  const kind =
    block.type === "audio" ? "audio" : block.mimeType === "image/svg+xml" ? "svg" : "image"
  if (stored.success)
    return [
      { kind, title: `Attached ${kind}`, source: { type: "media", ...stored.data } },
      ...documents
    ]
  if (block.type === "audio") return documents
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

/** The media one transcript item shows. Items never change in place, so each is read once. */
export function itemMedia(item: ChatItem): readonly MediaItem[] {
  if (item.type === "message") return item.media ?? NO_MEDIA
  if (item.type !== "tool") return NO_MEDIA
  const known = TOOL_MEDIA.get(item)
  if (known) return known
  const structured = item.call.structured
  const media = [
    ...(structured?.output && !("deferred" in structured.output) ? outputMedia(structured.output) : []),
    ...documentMedia(structured?.documents)
  ]
  TOOL_MEDIA.set(item, media)
  return media
}

export function sessionMedia(items: ChatItem[]): MediaItem[] {
  const unique = new Map<string, MediaItem>()
  for (const item of items) for (const entry of itemMedia(item)) unique.set(mediaKey(entry), entry)
  return [...unique.values()]
}

export function previewLink(pathname: string, hash: string): string {
  return `${pathname}?${new URLSearchParams({ panel: "preview", media: mediaHashSchema.parse(hash) })}`
}

/** The absolute path a Markdown image `src` names, relative ones resolved
 * against `cwd`. URLs, and paths that climb above the filesystem root, name none. */
export function markdownImagePath(src: string, cwd: string | null): string | null {
  if (!src || URL_SCHEME.test(src) || src.startsWith("//")) return null
  try {
    return resolvePath(decodeURIComponent(src.split(/[?#]/)[0]), cwd)
  } catch {
    return null
  }
}

export function revisionUrl({
  worktreeId,
  path,
  from,
  target,
  revision,
  base,
  side,
  node,
  instance
}: RevisionSource): string {
  const query = new URLSearchParams({ path, target, side })
  for (const [name, value] of Object.entries({ from, revision, base }))
    if (value !== undefined) query.set(name, value)
  return instancePath(
    `${nodePrefix(node)}/worktrees/${encodeURIComponent(worktreeId)}/git/blob?${query}`,
    instance
  )
}

export function worktreeImageUrl(
  path: string,
  tree: { id: string; root: string } | null,
  node?: NodeId,
  instance?: string
): string | null {
  if (!tree) return null
  const relative =
    tree.root && path.startsWith(`${tree.root}/`) ? path.slice(tree.root.length + 1) : path
  if (
    relative.startsWith("/") ||
    relative.includes("\\") ||
    relative.split("/").some((part) => part === "..")
  )
    return null
  return instancePath(`${nodePrefix(node)}/worktrees/${encodeURIComponent(tree.id)}/read?${new URLSearchParams({ path: relative })}`, instance)
}
