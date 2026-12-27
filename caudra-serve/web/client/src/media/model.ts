import type { ContentBlock } from "@agentclientprotocol/sdk"
import { z } from "zod"

import { toolOutputSchema, type DeferredOutput, type ToolOutput } from "@/acp/structured"
import { nestedScope } from "@/chat/child-calls"
import type { ChatItem } from "@/chat/types"
import { documentSchema, mediaHashSchema, storedMediaSchema, type DrawingCamera, type DrawingOutput, type HtmlRender, type SheetOutput, type SheetPreview, type StoredMedia, type SvgRender } from "./schema"
import { nodePrefix, type NodeId } from "@/lib/node"
import { baseName, resolvePath } from "@/lib/paths"
import type { DiffTarget } from "@/workbench/schema"

export type StoredSource = StoredMedia & { type: "media"; node?: NodeId }
export type FileSource = {
  type: "file"
  path: string
  worktreeId?: string
  /** The version of the file a viewer streams, as a probe of it named. Without one a viewer
   * shows the file as it is. */
  version?: string
  node?: NodeId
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
}
export type MediaSource = StoredSource | FileSource | RevisionSource
export type ImageSource =
  | StoredSource
  | { type: "base64"; data: string; media_type: string }
  | FileSource
  | RevisionSource
export type ImageMedia = { kind: "image"; title: string; source: ImageSource }
export type PdfMedia = { kind: "pdf"; title: string; source: MediaSource | null; pages: number }
export type HtmlMedia = { kind: "html"; title: string; source: MediaSource; render?: HtmlRender }
export type FileMedia = {
  kind: "csv" | "tsv" | "svg" | "markdown" | "audio" | "video"
  title: string
  source: MediaSource
  render?: SvgRender
}
export type InlineMedia = (HtmlMedia & { render: HtmlRender & { display: "inline" } }) | (FileMedia & { kind: "svg"; render: SvgRender })
/** An `.xlsx` workbook: a worktree file, or a version a `sheet` call stored, which also names the
 * workbook's absolute `path` and the top left of the sheet the call worked on. */
export type SheetMedia = { kind: "sheet"; title: string; source: MediaSource; path?: string; preview?: SheetPreview }
/** An `.excalidraw` drawing: a worktree file, or a version a `drawing` call stored, which also names
 * the drawing's absolute `path` and the area a `cameraUpdate` asked to show. */
export type DrawingMedia = { kind: "drawing"; title: string; source: MediaSource; path?: string; camera?: DrawingCamera }
export type MediaItem = ImageMedia | PdfMedia | HtmlMedia | FileMedia | SheetMedia | DrawingMedia
export type PreviewKind = MediaItem["kind"]
/** How media came into a conversation: a finished `result` of the agent's work, anything else it
 * `made`, what the user `attached`, or what the agent only `viewed`. */
export type MediaRole = "result" | "made" | "attached" | "viewed"
/** Media a card shows, and the scope the card is drawn under: the key of its transcript item, or
 * the nested scope of a call that a batch or snippet there ran. */
export interface ShownMedia {
  media: MediaItem
  scope: string
  role: MediaRole
}
const EXTENSIONS: Record<string, PreviewKind> = {
  csv: "csv",
  tsv: "tsv",
  svg: "svg",
  md: "markdown",
  markdown: "markdown",
  mdx: "markdown",
  html: "html",
  htm: "html",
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
const NO_MEDIA: readonly ShownMedia[] = []
const ITEM_MEDIA = new WeakMap<ChatItem, readonly ShownMedia[]>()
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
    version,
    node
  }: Omit<FileSource, "type" | "path"> & { contentType?: string } = {}
): MediaItem | null {
  const kind = previewKind({ filename: path, contentType })
  if (!kind) return null
  const source: FileSource = { type: "file", path, worktreeId, version, node }
  const title = path.split("/").at(-1) || path
  return kind === "pdf" ? { kind, title, source, pages: 0 } : { kind, title, source }
}

export function mediaKey(item: MediaItem): string {
  const source = item.source
  if (!source) return item.title
  switch (source.type) {
    case "media":
      return `${source.node ?? ""}:${source.sha256}`
    case "file":
      return `${source.version ? `${source.version}:` : ""}${source.node ?? ""}:${source.worktreeId ?? ""}:${source.path}`
    case "revision":
      return `revision:${source.node ?? ""}:${source.worktreeId}:${source.target}:${source.base ?? ""}:${source.revision ?? ""}:${source.from ?? ""}:${source.path}:${source.side}`
    case "base64":
      return source.data
  }
}

export function isInline(item: MediaItem): item is InlineMedia {
  if (item.kind === "html") return item.render?.display === "inline"
  return item.kind === "svg" && !!item.render && item.render.display !== "artifact"
}

export function renderScreenshot(image: { text: string; media?: StoredMedia }): string | null {
  if (image.media) return null
  const size = /^Saved a (\d+)x(\d+) screenshot of the page to /.exec(image.text)
  return size ? `${size[1]} × ${size[2]} px` : null
}

/** The media `output` shows, its own under `scope` and those of each call a batch or snippet ran
 * under that call's nested scope. */
function shownMedia(output: ToolOutput | DeferredOutput, scope: string, depth = 0): ShownMedia[] {
  if ("deferred" in output)
    return (output.renders ?? []).flatMap((render) => shownMedia(render.output, render.path.reduce(nestedScope, scope)))
  if (depth > 8) return []
  const children =
    "Code" in output
      ? (output.Code.calls ?? []).map((call) => call.hosted?.output)
      : "Batch" in output
        ? output.Batch.entries.map((entry) => entry.output)
        : null
  if (children === null) {
    const own = outputMedia(output).map((media) => ({ media, scope, role: outputRole(output) }))
    return [...own, ...compiledMedia(output).map((media) => ({ media, scope, role: "result" as const }))]
  }
  return children.flatMap((value, index) => {
    const parsed = toolOutputSchema.safeParse(value)
    return parsed.success ? shownMedia(parsed.data, nestedScope(scope, index), depth + 1) : []
  })
}

/** What the media `outputMedia` gives for `output` are to the conversation. */
function outputRole(output: ToolOutput): MediaRole {
  if ("HtmlRender" in output) return output.HtmlRender.display === "inline" ? "made" : "result"
  if ("SvgRender" in output) return output.SvgRender.display === "artifact" ? "result" : "made"
  if ("SavedImage" in output) return output.SavedImage.generated ? "result" : "made"
  if ("Sheet" in output) return versionRole(output.Sheet.action)
  if ("Drawing" in output) return versionRole(output.Drawing.action)
  return "WriteCode" in output ? "made" : "viewed"
}

function versionRole(action: SheetOutput["action"] | DrawingOutput["action"]): MediaRole {
  if (action === "create") return "result"
  return action === "open" || action === "read" ? "viewed" : "made"
}

/** The PDFs a `typst` compilation wrote, which its card links instead of showing. */
function compiledMedia(output: ToolOutput): MediaItem[] {
  if (!("Typst" in output)) return []
  return (output.Typst.written ?? []).flatMap((path) => fileMedia(path) ?? []).filter(({ kind }) => kind === "pdf")
}

/** The media the card of `output` shows, as an output that runs no calls of its own. */
export function outputMedia(output: ToolOutput): MediaItem[] {
  if ("Image" in output) {
    const { source, text } = output.Image
    return [outputImage(source, text)]
  }
  if ("Typst" in output || "Pdf" in output) {
    const { path, shown = [], previews = [] } = "Typst" in output ? output.Typst : output.Pdf
    return previews.map((source, index) => outputImage(source, `${baseName(path)}, page ${shown[index] ?? index + 1}`))
  }
  if ("WriteCode" in output || "ReadCode" in output) {
    const item = fileMedia("WriteCode" in output ? output.WriteCode.path : output.ReadCode.path)
    return item ? [item] : []
  }
  if ("SavedImage" in output) {
    if (renderScreenshot(output.SavedImage)) return []
    const { media, path, text } = output.SavedImage
    return [
      {
        kind: previewKind({ filename: path, declared: "image" }) === "svg" ? "svg" : "image",
        title: text || path,
        source: media ? { type: "media", ...media } : { type: "file", path }
      }
    ]
  }
  if ("HtmlRender" in output) {
    const render = output.HtmlRender
    return [{ kind: "html", title: render.title || HTML_TITLE, source: { type: "media", ...render.media }, render }]
  }
  if ("SvgRender" in output) {
    const render = output.SvgRender
    return [{ kind: "svg", title: render.title || "SVG", source: { type: "media", ...render.media }, render }]
  }
  if ("Sheet" in output) {
    const { path, media, preview } = output.Sheet
    return [{ kind: "sheet", title: baseName(path), source: { type: "media", ...media }, path, preview }]
  }
  if ("Drawing" in output) return [drawingMedia(output.Drawing)]
  return []
}

/** An image a tool output holds, titled `title`, or by its kind when that is empty. */
function outputImage(source: Extract<ToolOutput, { Image: unknown }>["Image"]["source"], title: string): MediaItem {
  const kind = previewKind({ declared: "image", contentType: source.media_type })
  if (kind === "svg" && source.type === "media") return { kind, title: title || "SVG", source }
  return { kind: "image", title: title || "Image", source }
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

/** The media one transcript item shows, each under the scope of the card that shows it. Items never
 * change in place, so each is read once. */
export function itemMedia(item: ChatItem): readonly ShownMedia[] {
  if (item.type !== "message" && item.type !== "tool") return NO_MEDIA
  const known = ITEM_MEDIA.get(item)
  if (known) return known
  const output = item.type === "tool" ? item.call.structured?.output : undefined
  const own = item.type === "message" ? (item.media ?? []) : documentMedia(item.call.structured?.documents)
  const role: MediaRole = item.type === "tool" ? "viewed" : item.role === "user" ? "attached" : "made"
  const shown = [
    ...(output ? shownMedia(output, item.key) : []),
    ...own.map((media) => ({ media, scope: item.key, role }))
  ]
  ITEM_MEDIA.set(item, shown)
  return shown
}

export function sessionMedia(items: ChatItem[]): MediaItem[] {
  const unique = new Map<string, MediaItem>()
  for (const item of items) for (const { media } of itemMedia(item)) unique.set(mediaKey(media), media)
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
  node
}: RevisionSource): string {
  const query = new URLSearchParams({ path, target, side })
  for (const [name, value] of Object.entries({ from, revision, base }))
    if (value !== undefined) query.set(name, value)
  return `${nodePrefix(node)}/worktrees/${encodeURIComponent(worktreeId)}/git/blob?${query}`
}

export function worktreeImageUrl(
  path: string,
  tree: { id: string; root: string } | null,
  node?: NodeId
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
  return `${nodePrefix(node)}/worktrees/${encodeURIComponent(tree.id)}/read?${new URLSearchParams({ path: relative })}`
}
