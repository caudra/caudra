import type { ContentBlock } from "@agentclientprotocol/sdk"
import { z } from "zod"
import { NEWER_SERVER } from "@/acp/composer"
import type { QueuedDelivery } from "@/acp/controls"
import { describeMarks, type Mark, type ShotElement } from "@/annotate/marks"
import { disjoint, expandedText, foldRanges, withoutExpanded, type Paste, type TextRange } from "@/composer/pastes"
import { within } from "@/lib/paths"
import { randomId } from "@/lib/random-id"

export const LARGE_PASTE_BYTES = 32 * 1024
export const MAX_IMAGE_BYTES = 5 * 1024 * 1024
export const MAX_PDF_BYTES = 5 * 1024 * 1024
export const PDF_TOO_LARGE = "PDFs must be 5 MiB or smaller."
export const MAX_ATTACHMENT_BYTES = MAX_IMAGE_BYTES
export const MAX_ATTACHMENTS = 8
export const MAX_TEXT_BYTES = 512 * 1024
export const MAX_PROMPT_WIRE_BYTES = 7 * 1024 * 1024
const DRAFT_JOINER = "\n"
export const ATTACH_LABEL = "Attach"
/** The file input the Attach menu's Images item opens. */
export const ATTACH_IMAGES = "Attach images"
export const ATTACH_ITEMS = { images: "Images", pdf: "PDF", mcp: "MCP resource" } as const
export const IMAGE_TYPES = ["image/png", "image/jpeg", "image/webp", "image/gif"]
export const UNSUPPORTED_IMAGE =
  "Use a PNG, JPEG, WebP or GIF image. HEIC and other file types are not supported."
export const IMAGE_TOO_LARGE = "Images must be 5 MiB or smaller."
export const ATTACHMENTS_TOO_LARGE = "Keep attachments under 5 MiB in total, with at most 8 files."
export const TEXT_TOO_LARGE = "Keep each message under 512 KiB of text."
export const PROMPT_TOO_LARGE = "This message is too large to send. Remove an attachment or shorten the text."
export const MAX_CONTEXT_BYTES = 16 * 1024
export const MAX_CONTEXT_TOTAL_BYTES = 64 * 1024
export const CONTEXT_TOO_LARGE = "Each quote must be 16 KiB or smaller. Select less text."
export const CONTEXTS_TOO_LARGE = "Keep quotes under 64 KiB in total. Remove one first."
const CONTEXT_SCHEME = "context:"
const FILE_SCHEME = "file:"
const MAX_WIRE_OFFSET = 2 ** 32 - 1
const wireOffset = z.number().int().nonnegative().max(MAX_WIRE_OFFSET)
const wireRangeSchema = z.object({ start: wireOffset, end: wireOffset })
const pasteMetaSchema = z.object({ caudra: z.object({ pasteRanges: z.array(z.unknown()) }) })
export const WITH_MARKS = ", with marks"
const ATTACHMENT_LABELS: Record<Attachment["kind"], string> = {
  image: "Image",
  resource: "File",
  text: "Text",
  context: "Quote"
}

export interface ContextSource {
  kind: "selection" | "file" | "browser" | "resource"
  uri?: string
  line?: number
}
export interface Context {
  label: string
  text: string
  source?: ContextSource
}
/** The marks drawn on an image, and the image as it was before them. */
export interface Annotation {
  original: { mimeType: string; data: string; size: number }
  list: Mark[]
  width: number
  height: number
}
export type Attachment = { id: string; name: string; size: number } & (
  | {
      kind: "image"
      mimeType: string
      data: string
      elements?: ShotElement[]
      marks?: Annotation
      /** What the model reads beside the image, such as what a picture of a drawing leaves out. */
      note?: string
    }
  | {
      kind: "text"
      text: string
      inline?: true
      /** The name the model reads in its heading in place of `name`, when `name` comes from a
       * file and so belongs only inside `text`. */
      sentName?: string
    }
  | { kind: "context"; text: string; source?: ContextSource }
  | { kind: "resource"; block: Exclude<ContentBlock, { type: "text" | "image" }> }
)
export type ContextAttachment = Extract<Attachment, { kind: "context" }>
export type ImageAttachment = Extract<Attachment, { kind: "image" }>
export interface Draft {
  text: string
  attachments: Attachment[]
  /** What the paste chips in `text` hold, by the id their labels name. */
  pastes?: Paste[]
}
export type Delivery = QueuedDelivery | "steer"
export const EMPTY_DRAFT: Draft = { text: "", attachments: [] }

/** `first`, then what `second` adds to it, chips renumbered where the two would clash. */
export function joinedDrafts(first: Draft, second: Draft): Draft {
  if (!second.text && !second.attachments.length) return first
  const [kept, added] = disjoint(first, second)
  const pastes = [...kept.pastes, ...added.pastes]
  return {
    text: [kept.text, added.text].filter(Boolean).join(DRAFT_JOINER),
    attachments: [...first.attachments, ...second.attachments],
    ...(pastes.length && { pastes })
  }
}

/** `whole` without the `part` that `joinedDrafts` added to it: the last
 * occurrence of `part`'s expanded text in `whole`'s, with the line break that
 * joined it, and `part`'s attachments. */
export function withoutDraft(whole: Draft, part: Draft): Draft {
  const ids = new Set(part.attachments.map((attachment) => attachment.id))
  const left = { ...whole, attachments: whole.attachments.filter((attachment) => !ids.has(attachment.id)) }
  const text = expandedText(whole).text
  const removed = expandedText(part).text
  const at = removed ? text.lastIndexOf(removed) : -1
  if (at < 0) return left.attachments.length === whole.attachments.length ? whole : left
  const end = at + removed.length
  const [start, stop] = at >= DRAFT_JOINER.length && text.startsWith(DRAFT_JOINER, at - DRAFT_JOINER.length)
    ? [at - DRAFT_JOINER.length, end]
    : [at, text.startsWith(DRAFT_JOINER, end) ? end + DRAFT_JOINER.length : end]
  return { ...left, text: withoutExpanded(whole, start, stop) }
}

export function byteLength(text: string): number {
  return new TextEncoder().encode(text).length
}

export function largePaste(text: string): boolean {
  return byteLength(text) >= LARGE_PASTE_BYTES
}

export function imageRefusal(file: Pick<File, "size" | "type">): string | null {
  if (!IMAGE_TYPES.includes(file.type)) return UNSUPPORTED_IMAGE
  return file.size > MAX_IMAGE_BYTES ? IMAGE_TOO_LARGE : null
}

export function draftRefusal(draft: Draft): string | null {
  const textBytes =
    byteLength(expandedText(draft).text) +
    draft.attachments.reduce(
      (size, item) =>
        size +
        (item.kind === "text" ||
        item.kind === "context" ||
        (item.kind === "resource" && item.block.type === "resource" && "text" in item.block.resource)
          ? item.size
          : item.kind === "image"
            ? byteLength(marksText(item) ?? "") + byteLength(item.note ?? "")
            : 0),
      0
    )
  if (textBytes > MAX_TEXT_BYTES) return TEXT_TOO_LARGE
  const contexts = draft.attachments.filter((item) => item.kind === "context")
  if (contexts.some((item) => item.size > MAX_CONTEXT_BYTES)) return CONTEXT_TOO_LARGE
  if (contexts.reduce((size, item) => size + item.size, 0) > MAX_CONTEXT_TOTAL_BYTES)
    return CONTEXTS_TOO_LARGE
  if (
    draft.attachments.length - contexts.length > MAX_ATTACHMENTS ||
    draft.attachments.reduce((size, item) => size + item.size, 0) > MAX_ATTACHMENT_BYTES
  )
    return ATTACHMENTS_TOO_LARGE
  if (byteLength(JSON.stringify(promptBlocks(draft))) > MAX_PROMPT_WIRE_BYTES) return PROMPT_TOO_LARGE
  return null
}

export function hasPrompt(draft: Draft): boolean {
  return draft.text.trim() !== "" || draft.attachments.length > 0
}

/** What the model reads about the marks on `image`, or null when it has none. */
export function marksText(image: ImageAttachment): string | null {
  const { marks } = image
  return marks?.list.length
    ? describeMarks(marks.list, { name: image.name, width: marks.width, height: marks.height }, image.elements)
    : null
}

export function promptBlocks(draft: Draft): ContentBlock[] {
  const { text, ranges } = expandedText(draft)
  return [
    ...(text.trim() ? [{ type: "text" as const, text, ...(ranges.length && { _meta: { caudra: { pasteRanges: ranges } } }) }] : []),
    ...draft.attachments.flatMap((attachment): ContentBlock[] => {
      switch (attachment.kind) {
        case "resource":
          return [attachment.block]
        case "context":
          return [textResource(contextUri(attachment), attachment.text)]
        case "text":
          return attachment.inline ? [{ type: "text", text: attachment.text }] : [textResource(attachmentUri(attachment.id, attachment.sentName ?? attachment.name), attachment.text)]
        case "image": {
          const marks = marksText(attachment)
          return [
            { type: "image", mimeType: attachment.mimeType, data: attachment.data },
            ...(marks ? [textResource(attachmentUri(attachment.id, `Marks on ${attachment.name}`), marks)] : []),
            ...(attachment.note ? [textResource(attachmentUri(attachment.id, `Note on ${attachment.name}`), attachment.note)] : [])
          ]
        }
      }
    })
  ]
}

/** The text `attachment` sends that its owner can edit: a quote, a pasted
 * text, or an embedded text resource; null for images, links and binary files. */
export function attachmentText(attachment: Attachment): string | null {
  switch (attachment.kind) {
    case "context":
    case "text":
      return attachment.text
    case "resource":
      return attachment.block.type === "resource" && "text" in attachment.block.resource ? attachment.block.resource.text : null
    case "image":
      return null
  }
}

/** `attachment` sending `text` in place of what `attachmentText` reads, its size to match. */
export function withText(attachment: Attachment, text: string): Attachment {
  const size = byteLength(text)
  if (attachment.kind === "context" || attachment.kind === "text") return { ...attachment, text, size }
  if (attachment.kind !== "resource" || attachment.block.type !== "resource" || !("text" in attachment.block.resource)) return attachment
  return { ...attachment, size, block: { ...attachment.block, resource: { ...attachment.block.resource, text } } }
}

/** The line the agent reads above `attachment`'s text, as caudra-acp's
 * `extract_prompt_content` writes it; null when its text goes in as is. */
export function sentHeading(attachment: Attachment): string | null {
  const [block] = promptBlocks({ text: "", attachments: [attachment] })
  return block?.type === "resource" && "text" in block.resource ? `--- ${block.resource.uri} ---` : null
}

/** The path a `file:` URI names, or null for any other URI. */
export function fileUriPath(uri: string): string | null {
  if (!uri.startsWith(FILE_SCHEME)) return null
  try {
    return decodeURIComponent(new URL(uri).pathname)
  } catch {
    return null
  }
}

function attachmentUri(id: string, name: string) {
  return `attachment:${id}/${encodeURIComponent(name)}`
}

function textResource(uri: string, text: string): ContentBlock {
  return { type: "resource", resource: { uri, mimeType: "text/plain", text } }
}

export function contextUri({ name, source }: ContextAttachment): string {
  if (!source?.uri) return `${CONTEXT_SCHEME}${encodeURIComponent(name)}`
  return source.line ? `${source.uri}#L${source.line}` : source.uri
}

export function contextAttachment({ label, text, source }: Context): ContextAttachment {
  return { id: randomId(), kind: "context", name: label, size: byteLength(text), text, source }
}

/** Attachments for those of `contexts` that `draft` does not already quote, by name and text. */
export function unquoted(draft: Draft, contexts: readonly Context[]): ContextAttachment[] {
  return contexts
    .filter(({ label, text }) => !draft.attachments.some((item) => item.kind === "context" && item.name === label && item.text === text))
    .map(contextAttachment)
}

export function promptLabel(draft: Draft): string {
  return [
    expandedText(draft).text,
    ...draft.attachments.map(
      (item) =>
        item.kind === "text" && item.inline ? item.text : `[${ATTACHMENT_LABELS[item.kind]}: ${item.name}${item.kind === "image" && item.marks?.list.length ? WITH_MARKS : ""}]`
    )
  ]
    .filter(Boolean)
    .join("\n")
}

type AttachmentFile = File | (Pick<File, "name" | "type" | "size"> & { base64(): Promise<string> })

export async function imageAttachment(file: AttachmentFile): Promise<Attachment> {
  const refusal = imageRefusal(file)
  if (refusal) throw new Error(refusal)
  const data = await fileBase64(file)
  return {
    id: randomId(),
    kind: "image",
    name: file.name || "Pasted image",
    size: file.size,
    mimeType: file.type,
    data
  }
}

function fileBase64(file: AttachmentFile): Promise<string> {
  if ("base64" in file) return file.base64()
  return new Promise<string>((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => resolve(String(reader.result).split(",")[1])
    reader.onerror = () => reject(new Error(`Could not read ${file.name}. Try attaching it again.`))
    reader.readAsDataURL(file)
  })
}

export async function readAttachment(file: AttachmentFile, pdf: boolean): Promise<Attachment> {
  if (file.type !== "application/pdf") return imageAttachment(file)
  if (!pdf) throw new Error(NEWER_SERVER)
  if (file.size > MAX_PDF_BYTES) throw new Error(PDF_TOO_LARGE)
  const id = randomId()
  return {
    id,
    kind: "resource",
    name: file.name,
    size: file.size,
    block: {
      type: "resource",
      resource: {
        uri: attachmentUri(id, file.name),
        mimeType: "application/pdf",
        blob: await fileBase64(file)
      }
    }
  }
}

export function fileMention(cwd: string, path: string): Attachment | null {
  if (
    !cwd.startsWith("/") ||
    path.startsWith("/") ||
    path.includes("\\") ||
    path.split("/").some((part) => part === ".." || part === "." || part === "") ||
    path.includes("\0")
  )
    return null
  const uri = `file://${cwd.replace(/\/$/, "").split("/").map(encodeURIComponent).join("/")}/${path.split("/").map(encodeURIComponent).join("/")}`
  return {
    id: randomId(),
    kind: "resource",
    name: path,
    size: 0,
    block: { type: "resource_link", name: path, uri }
  }
}

/** `path`, relative to the worktree at `root`, as a session working in
 * `cwd` names it, or null when the file lies outside `cwd`. */
export function worktreePathIn(cwd: string, root: string, path: string): string | null {
  if (cwd === root) return path
  if (!within(root, cwd)) return null
  const prefix = `${cwd.slice(root.length + 1)}/`
  return path.startsWith(prefix) ? path.slice(prefix.length) : null
}

/** Links `path`, relative to the worktree at `root`, for a session working
 * in `cwd`, or null when the file lies outside `cwd`. */
export function worktreeFileMention(cwd: string, root: string, path: string): Attachment | null {
  const inside = worktreePathIn(cwd, root, path)
  return inside === null ? null : fileMention(cwd, inside)
}

/** The folds a text block's `_meta.caudra.pasteRanges` names, moved by
 * `base`. A range that is not two whole offsets within the block is dropped;
 * `foldRanges` drops the rest that the server would. */
function blockPasteRanges(block: Extract<ContentBlock, { type: "text" }>, base: number): TextRange[] {
  const entries = pasteMetaSchema.safeParse(block._meta).data?.caudra.pasteRanges ?? []
  return entries.flatMap((entry) => {
    const range = wireRangeSchema.safeParse(entry).data
    return range && range.end <= block.text.length ? [{ start: base + range.start, end: base + range.end }] : []
  })
}

export function draftFromBlocks(blocks: ContentBlock[]): Draft {
  let text: string | null = null
  const ranges: TextRange[] = []
  const attachments: Attachment[] = []
  for (const block of blocks) {
    const id = randomId()
    if (block.type === "text") {
      ranges.push(...blockPasteRanges(block, text === null ? 0 : text.length + DRAFT_JOINER.length))
      text = text === null ? block.text : `${text}${DRAFT_JOINER}${block.text}`
    } else if (block.type === "image")
      attachments.push({
        id,
        kind: "image",
        name: "Image",
        data: block.data,
        mimeType: block.mimeType,
        size: Math.floor((block.data.length * 3) / 4)
      })
    else {
      const name =
        block.type === "resource_link"
          ? block.name
          : block.type === "resource"
            ? resourceName(block.resource.uri)
            : "Audio"
      const size =
        block.type === "resource"
          ? "text" in block.resource
            ? byteLength(block.resource.text)
            : Math.floor((block.resource.blob.length * 3) / 4)
          : 0
      attachments.push({ id, kind: "resource", name, size, block })
    }
  }
  return { ...foldRanges(text ?? "", ranges), attachments }
}

function resourceName(uri: string): string {
  const name = uri.split("/").at(-1) || "Document"
  try {
    return decodeURIComponent(name)
  } catch {
    return name
  }
}

export function textAttachment(text: string): Extract<Attachment, { kind: "text" }> {
  return { id: randomId(), kind: "text", name: "Pasted text.txt", size: byteLength(text), text }
}
