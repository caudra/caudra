import type { z } from "zod"

import { Refused, signedIn, type Send } from "@/lib/api"
import type { NodeId } from "@/lib/node"
import { instancePath } from "@/nodes/routing"
import type { Worktree } from "@/projects/api"
import { SignedOut } from "@/store/shell"
import {
  frameTicketSchema,
  frameTicketUrl,
  mediaUrl,
  playTicketSchema,
  svgFrameTicketSchema
} from "./schema"
import { revisionUrl, worktreeImageUrl, type ImageSource, type MediaSource } from "./model"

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
const NO_REVISION_TICKET = "A file from a revision opens from its bytes, not a ticket."
type MediaWorktree = Pick<Worktree, "id" | "root" | "node" | "instance">

export function mediaRequest(path: string, init?: RequestInit) {
  return signedIn(globalThis.fetch.bind(globalThis), localStorage)(path, init)
}

export function sourceUrl(
  source: MediaSource,
  tree: MediaWorktree | null = null,
  node?: NodeId,
  instance?: string
): string {
  node = source.node ?? tree?.node ?? node
  instance = source.instance ?? tree?.instance ?? instance
  if (source.type === "media") return mediaUrl(source.sha256, node, instance)
  if (source.type === "revision") return revisionUrl({ ...source, node, instance })
  const url = worktreeImageUrl(
    source.path,
    source.worktreeId ? { id: source.worktreeId, root: "" } : tree,
    node
  )
  if (!url) throw new Error("This file is outside the current worktree.")
  return instancePath(source.includeIgnored ? `${url}&include_ignored=true` : url, instance)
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
  send: Send = mediaRequest,
  node?: NodeId,
  instance?: string
): Promise<string> {
  const response = await send(frameTicketUrl(hash, node, instance), { method: "POST", signal })
  const { url } = frameTicketSchema.parse(await response.json())
  if (
    !url.startsWith(`${mediaUrl(hash, node)}/frame?`) ||
    new URL(url, location.origin).searchParams.get("instance") !== (instance ?? null)
  )
    throw new Error("The preview ticket belongs to another media item.")
  return url
}

async function sourceTicket<T extends { url: string }>(
  source: MediaSource,
  kind: "play" | "svg-frame",
  schema: z.ZodType<T>,
  signal: AbortSignal,
  tree: MediaWorktree | null,
  send: Send,
  node?: NodeId,
  instance?: string
): Promise<T> {
  if (source.type === "revision") throw new Error(NO_REVISION_TICKET)
  const sourcePath = new URL(sourceUrl(source, tree, node, instance), location.origin)
  const base =
    source.type === "media" ? sourcePath.pathname : sourcePath.pathname.replace(/\/read$/, "")
  const path = sourcePath.searchParams.get("path")
  const includeIgnored = source.type === "file" && !!source.includeIgnored
  const selected = sourcePath.searchParams.get("instance")
  const response = await send(instancePath(`${base}/${kind}-ticket`, selected ?? undefined), {
    method: "POST",
    signal,
    ...(source.type === "file" && {
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ path, include_ignored: includeIgnored })
    })
  })
  const ticket = schema.parse(await response.json())
  const url = new URL(ticket.url, location.origin)
  if (
    url.pathname !== `${base}/${kind}` ||
    url.searchParams.get("instance") !== selected ||
    url.searchParams.get("path") !== path ||
    (url.searchParams.get("include_ignored") === "true") !== includeIgnored
  )
    throw new Error("The preview ticket belongs to another media item.")
  return ticket
}

export function playTicket(
  source: MediaSource,
  signal: AbortSignal,
  tree: MediaWorktree | null = null,
  send: Send = mediaRequest,
  node?: NodeId,
  instance?: string
) {
  return sourceTicket(source, "play", playTicketSchema, signal, tree, send, node, instance)
}

export async function svgFrameTicket(
  source: MediaSource,
  signal: AbortSignal,
  tree: MediaWorktree | null = null,
  send: Send = mediaRequest,
  node?: NodeId,
  instance?: string
) {
  return (await sourceTicket(source, "svg-frame", svgFrameTicketSchema, signal, tree, send, node, instance)).url
}

export async function imageBlob(
  source: ImageSource,
  signal: AbortSignal,
  tree: MediaWorktree | null = null,
  node?: NodeId,
  instance?: string
): Promise<Blob> {
  let blob: Blob
  if (source.type === "base64") {
    if (source.data.length > MAX_BASE64_CHARS || !IMAGE_TYPES.has(source.media_type))
      throw new Error("This image format cannot be previewed.")
    blob = new Blob([Uint8Array.from(atob(source.data), (char) => char.charCodeAt(0))], {
      type: source.media_type
    })
  } else {
    const url = sourceUrl(source, tree, node, instance)
    blob = await (await mediaRequest(url, { signal })).blob()
  }
  if (!IMAGE_TYPES.has(blob.type.split(";")[0]))
    throw new Error("This image format cannot be previewed.")
  return blob
}

/** The bytes `source` names as an object URL, which the caller revokes. */
export async function sourceObjectUrl(
  source: MediaSource,
  signal: AbortSignal,
  tree: MediaWorktree | null = null,
  node?: NodeId,
  instance?: string
): Promise<string> {
  const response = await mediaRequest(sourceUrl(source, tree, node, instance), { signal })
  return URL.createObjectURL(await response.blob())
}

/** An SVG as a data URL, for an `<img>`: there its scripts never run, and
 * opened on its own it has no origin to reach this page's. */
export async function svgDataUrl(blob: Blob): Promise<string> {
  return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(await blob.text())}`
}

export function downloadBlob(blob: Blob, name: string) {
  const url = URL.createObjectURL(blob)
  const anchor = document.createElement("a")
  anchor.href = url
  anchor.download = name.replace(/[\\/]/g, "_")
  anchor.click()
  setTimeout(() => URL.revokeObjectURL(url), 60_000)
}
