import type { ContentBlock } from "@agentclientprotocol/sdk"

export const LARGE_PASTE_BYTES = 32 * 1024
export const MAX_IMAGE_BYTES = 5 * 1024 * 1024
export const MAX_ATTACHMENT_BYTES = MAX_IMAGE_BYTES
export const MAX_ATTACHMENTS = 8
export const MAX_TEXT_BYTES = 512 * 1024
export const MAX_PROMPT_WIRE_BYTES = 7 * 1024 * 1024
export const IMAGE_TYPES = ["image/png", "image/jpeg", "image/webp", "image/gif"]
export const UNSUPPORTED_IMAGE =
  "Use a PNG, JPEG, WebP or GIF image. HEIC and other file types are not supported."
export const IMAGE_TOO_LARGE = "Images must be 5 MiB or smaller."
export const ATTACHMENTS_TOO_LARGE = "Keep attachments under 5 MiB in total, with at most 8 files."
export const TEXT_TOO_LARGE = "Keep each message under 512 KiB of text."
export const PROMPT_TOO_LARGE = "This message is too large to send. Remove an attachment or shorten the text."

export type Attachment = { id: string; name: string; size: number } & (
  | { kind: "image"; mimeType: string; data: string }
  | { kind: "text"; text: string }
)
export interface Draft {
  text: string
  attachments: Attachment[]
}
export type Delivery = "queue" | "steer"
export const EMPTY_DRAFT: Draft = { text: "", attachments: [] }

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
    byteLength(draft.text) +
    draft.attachments.reduce((size, item) => size + (item.kind === "text" ? item.size : 0), 0)
  if (textBytes > MAX_TEXT_BYTES) return TEXT_TOO_LARGE
  if (
    draft.attachments.length > MAX_ATTACHMENTS ||
    draft.attachments.reduce((size, item) => size + item.size, 0) > MAX_ATTACHMENT_BYTES
  )
    return ATTACHMENTS_TOO_LARGE
  if (byteLength(JSON.stringify(promptBlocks(draft))) > MAX_PROMPT_WIRE_BYTES) return PROMPT_TOO_LARGE
  return null
}

export function hasPrompt(draft: Draft): boolean {
  return draft.text.trim() !== "" || draft.attachments.length > 0
}

export function promptBlocks(draft: Draft): ContentBlock[] {
  return [
    ...(draft.text.trim() ? [{ type: "text" as const, text: draft.text }] : []),
    ...draft.attachments.map(
      (attachment): ContentBlock =>
        attachment.kind === "image"
          ? { type: "image", mimeType: attachment.mimeType, data: attachment.data }
          : {
              type: "resource",
              resource: {
                uri: `attachment:${attachment.id}/${encodeURIComponent(attachment.name)}`,
                mimeType: "text/plain",
                text: attachment.text,
              },
            }
    ),
  ]
}

export function promptLabel(draft: Draft): string {
  return [
    draft.text,
    ...draft.attachments.map((item) => `[${item.kind === "image" ? "Image" : "Text"}: ${item.name}]`),
  ]
    .filter(Boolean)
    .join("\n")
}

export async function imageAttachment(file: File): Promise<Attachment> {
  const refusal = imageRefusal(file)
  if (refusal) throw new Error(refusal)
  const data = await new Promise<string>((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => resolve(String(reader.result).split(",")[1])
    reader.onerror = () => reject(new Error(`Could not read ${file.name}. Try attaching it again.`))
    reader.readAsDataURL(file)
  })
  return {
    id: crypto.randomUUID(),
    kind: "image",
    name: file.name || "Pasted image",
    size: file.size,
    mimeType: file.type,
    data,
  }
}

export function textAttachment(text: string): Attachment {
  return { id: crypto.randomUUID(), kind: "text", name: "Pasted text.txt", size: byteLength(text), text }
}
