import { Refused, signedIn, type Send } from "@/lib/api"
import { SignedOut } from "@/store/shell"
import { frameTicketSchema, frameTicketUrl, mediaUrl } from "./schema"
import { worktreeImageUrl, type ImageSource, type MediaSource } from "./model"

export const UNAVAILABLE = "No longer available"
const IMAGE_TYPES = new Set([
  "image/png",
  "image/jpeg",
  "image/gif",
  "image/webp",
  "image/avif",
  "image/bmp"
])
const MAX_BASE64_CHARS = 32 * 1024 * 1024

export function mediaRequest(path: string, init?: RequestInit) {
  return signedIn(globalThis.fetch.bind(globalThis), localStorage)(path, init)
}

export function sourceUrl(
  source: MediaSource,
  tree: { id: string; root: string } | null = null
): string {
  if (source.type === "media") return mediaUrl(source.sha256)
  const url = worktreeImageUrl(
    source.path,
    source.worktreeId ? { id: source.worktreeId, root: "" } : tree
  )
  if (!url) throw new Error("This file is outside the current worktree.")
  return source.includeIgnored ? `${url}&include_ignored=true` : url
}

export function mediaError(error: unknown): string {
  const status =
    error instanceof Refused
      ? error.status
      : error instanceof Error && "status" in error
        ? error.status
        : null
  if (status === 404 || status === 410) return UNAVAILABLE
  if (error instanceof SignedOut || status === 401) return "Sign in to view this media."
  return error instanceof Error ? error.message : "Could not load this media."
}

export async function frameTicket(
  hash: string,
  signal: AbortSignal,
  send: Send = mediaRequest
): Promise<string> {
  const response = await send(frameTicketUrl(hash), { method: "POST", signal })
  const { url } = frameTicketSchema.parse(await response.json())
  if (!url.startsWith(`${mediaUrl(hash)}/frame?`))
    throw new Error("The preview ticket belongs to another media item.")
  return url
}

export async function imageBlob(
  source: ImageSource,
  signal: AbortSignal,
  tree: { id: string; root: string } | null = null
): Promise<Blob> {
  let blob: Blob
  if (source.type === "base64") {
    if (source.data.length > MAX_BASE64_CHARS || !IMAGE_TYPES.has(source.media_type))
      throw new Error("This image format cannot be previewed.")
    blob = new Blob([Uint8Array.from(atob(source.data), (char) => char.charCodeAt(0))], {
      type: source.media_type
    })
  } else {
    const url = sourceUrl(source, tree)
    blob = await (await mediaRequest(url, { signal })).blob()
  }
  if (!IMAGE_TYPES.has(blob.type.split(";")[0]))
    throw new Error("This image format cannot be previewed.")
  return blob
}

export function downloadBlob(blob: Blob, name: string) {
  const url = URL.createObjectURL(blob)
  const anchor = document.createElement("a")
  anchor.href = url
  anchor.download = name.replace(/[\\/]/g, "_")
  anchor.click()
  setTimeout(() => URL.revokeObjectURL(url), 60_000)
}
