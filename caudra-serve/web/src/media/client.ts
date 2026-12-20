import type { z } from "zod"

import { Refused, signedIn, type Send } from "@/lib/api"
import { fromBase64 } from "@/lib/base64"
import { clip } from "@/lib/clip"
import { framePath, SELF_NODE, type NodeId } from "@/lib/node"
import { SignedOut } from "@/store/shell"
import {
  downloadTicketSchema,
  frameTicketSchema,
  frameTicketUrl,
  mediaUrl,
  playTicketSchema,
  svgFrameTicketSchema
} from "@/media/schema"
import type { FileSource, ImageSource, MediaSource } from "@/media/model"
import { previewSourceUrl, SESSION_FIELD, sourceUrl, type MediaWorktree } from "@/media/source"
import { taggedVersionSchema, VERSION_FIELD } from "@/workbench/schema"

export const UNAVAILABLE = "No longer available"
export const LOADING_IMAGE = "Loading image…"
const UNPREVIEWABLE = "This image format cannot be previewed."
const NOT_MODIFIED = 304
const PRECONDITION_FAILED = 412
const NOT_STREAMED = 415
const RETRY_DELAYS_MS = [200, 700]
const GATEWAY_ERRORS = new Set([502, 503, 504])
const IMAGE_TYPES = new Set([
  "image/png",
  "image/jpeg",
  "image/gif",
  "image/webp",
  "image/avif",
  "image/bmp"
])
const MAX_BASE64_CHARS = 32 * 1024 * 1024
/** The most of a refused read's body a viewer reads, past which the refusal gives only its status. */
export const MAX_REFUSAL_BYTES = 16 * 1024
/** The most characters of why a read failed that a viewer shows. */
export const MAX_ERROR_CHARS = 300
const NO_REVISION_TICKET = "A file from a revision opens from its bytes, not a ticket."
/** Where an image source is read from: the worktree its file paths resolve
 * in, the node, and the root session that shows it. */
export type ImageTarget = {
  tree?: MediaWorktree | null
  node?: NodeId
  session?: string
}
export type ImageRead = { blob: Blob; etag: string | null }

export function imageNode(source: ImageSource, { tree, node }: ImageTarget): NodeId {
  if (source.type === "base64") return SELF_NODE
  if (source.type === "media") return source.node ?? node ?? tree?.node ?? SELF_NODE
  return source.node ?? tree?.node ?? node ?? SELF_NODE
}

export function mediaRequest(path: string, init?: RequestInit) {
  return signedIn(globalThis.fetch.bind(globalThis), localStorage, MAX_REFUSAL_BYTES)(path, init)
}

export class InterruptedRead extends Error {}

export function backoff(signal: AbortSignal, ms: number) {
  return new Promise<void>((resolve, reject) => {
    signal.throwIfAborted()
    const aborted = () => { clearTimeout(timer); reject(signal.reason) }
    const timer = setTimeout(() => { signal.removeEventListener("abort", aborted); resolve() }, ms)
    signal.addEventListener("abort", aborted, { once: true })
  })
}

async function retryRead<T>(signal: AbortSignal, read: (send: Send) => Promise<T>): Promise<T> {
  for (let attempt = 0; ; attempt++) {
    signal.throwIfAborted()
    let refused: number | null = null
    const send = signedIn(async (path, init) => {
      const response = await fetch(path, init)
      if (!response.ok) refused = response.status
      return response
    }, localStorage, MAX_REFUSAL_BYTES)
    try {
      return await read(send)
    } catch (error) {
      signal.throwIfAborted()
      if (refused === null && !(error instanceof TypeError)) throw error
      if (refused !== null && !GATEWAY_ERRORS.has(refused)) {
        if (error instanceof TypeError) throw new Refused(`HTTP ${refused}`, refused)
        throw error
      }
      const delay = RETRY_DELAYS_MS[attempt]
      if (delay === undefined) {
        throw new InterruptedRead(refused ? `Could not load preview (HTTP ${refused}).` : "The connection was interrupted.")
      }
      await backoff(signal, delay + Math.random() * delay / 2)
    }
  }
}

export function probeMedia(hash: string, signal: AbortSignal, node?: NodeId, session?: string) {
  const url = sessionHint(mediaUrl(hash, node), session, node)
  return retryRead(signal, (send) => send(url, { method: "HEAD", signal }))
}

function statusOf(error: unknown): unknown {
  return error instanceof Refused
    ? error.status
    : error instanceof Error && "status" in error
      ? error.status
      : null
}

/** Whether `error` refused a read of a file at a version the file has since left. */
export function changedSince(error: unknown): boolean {
  return statusOf(error) === PRECONDITION_FAILED
}

export function mediaError(error: unknown): string {
  const status = statusOf(error)
  if (status === 404 || status === 410) return UNAVAILABLE
  if (error instanceof SignedOut || status === 401) return "Sign in to view this media."
  return error instanceof Error ? clip(error.message, MAX_ERROR_CHARS) : "Could not load this media."
}

function sessionHint(path: string, session?: string, node?: NodeId) {
  if (!session) return path
  const query = new URLSearchParams({ [SESSION_FIELD]: session })
  if (node && node !== SELF_NODE) query.set("session", session)
  return `${path}${path.includes("?") ? "&" : "?"}${query}`
}

export async function frameTicket(
  hash: string,
  signal: AbortSignal,
  send: Send = mediaRequest,
  node?: NodeId,
  session?: string
): Promise<string> {
  const response = await send(sessionHint(frameTicketUrl(hash, node), session, node), { method: "POST", signal })
  const { url } = frameTicketSchema.parse(await response.json())
  if (!url.startsWith(`${framePath(mediaUrl(hash, node))}/frame?`))
    throw new Error("The preview ticket belongs to another media item.")
  return sessionHint(url, session)
}

async function sourceTicket<T extends { url: string }>(
  source: MediaSource,
  kind: "play" | "svg-frame" | "download",
  schema: z.ZodType<T>,
  signal: AbortSignal | undefined,
  tree: MediaWorktree | null,
  send: Send,
  node?: NodeId,
  session?: string
): Promise<T> {
  if (source.type === "revision") throw new Error(NO_REVISION_TICKET)
  const sourcePath = new URL(sourceUrl(source, tree, node), location.origin)
  const base =
    source.type === "media" ? sourcePath.pathname : sourcePath.pathname.replace(/\/read$/, "")
  const path = sourcePath.searchParams.get("path")
  const version = kind === "play" && source.type === "file" ? source.version : undefined
  const response = await send(sessionHint(`${base}/${kind}-ticket`, session, source.node ?? tree?.node ?? node), {
    method: "POST",
    signal,
    ...(source.type === "file" && {
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        path,
        ...(version !== undefined && { [VERSION_FIELD]: version })
      })
    })
  })
  const ticket = schema.parse(await response.json())
  const url = new URL(ticket.url, location.origin)
  if (
    url.pathname !== framePath(`${base}/${kind}`) ||
    url.searchParams.get("path") !== path ||
    url.searchParams.get(VERSION_FIELD) !== (version ?? null)
  )
    throw new Error("The preview ticket belongs to another media item.")
  return ticket
}

/** Where a viewer reads `source` in ranges. A worktree file is read at the version its source
 * names, or else at the one a probe of it finds, so every range it reads is of one version. One
 * the server does not stream, such as a PDF with bytes before its header, is read as it is. */
export async function rangedUrl(
  source: MediaSource,
  signal: AbortSignal,
  tree: MediaWorktree | null = null,
  node?: NodeId
): Promise<string> {
  if (source.type !== "file") return sourceUrl(source, tree, node)
  if (source.version !== undefined) return previewSourceUrl(source, tree, node, source.version)
  try {
    const { headers } = await mediaRequest(previewSourceUrl(source, tree, node), { method: "HEAD", signal })
    return previewSourceUrl(source, tree, node, taggedVersionSchema.parse(headers.get("ETag")))
  } catch (error) {
    if (statusOf(error) === NOT_STREAMED) return sourceUrl(source, tree, node)
    throw error
  }
}

/** Saves the worktree file `source` names through a download ticket, so the browser fetches it
 * however large it is. */
export async function downloadFile(
  source: FileSource,
  tree: MediaWorktree | null,
  node?: NodeId,
  signal?: AbortSignal
) {
  const ticket = await sourceTicket(source, "download", downloadTicketSchema, signal, tree, mediaRequest, node)
  downloadUrl(ticket.url)
}

export function playTicket(
  source: MediaSource,
  signal: AbortSignal,
  tree: MediaWorktree | null = null,
  send: Send = mediaRequest,
  node?: NodeId
) {
  return sourceTicket(source, "play", playTicketSchema, signal, tree, send, node)
}

export async function svgFrameTicket(
  source: MediaSource,
  signal: AbortSignal,
  tree: MediaWorktree | null = null,
  send: Send = mediaRequest,
  node?: NodeId,
  session?: string
) {
  const shownIn = source.type === "media" ? session : undefined
  const ticket = await sourceTicket(source, "svg-frame", svgFrameTicketSchema, signal, tree, send, node, shownIn)
  return sessionHint(ticket.url, shownIn)
}

/** Fetches the image `source` names, or null when the server says the copy
 * tagged `etag` is still current. A stored image names `session`, the root
 * session that shows it, so the server finds its reference there first. */
export async function fetchImage(
  source: ImageSource,
  signal: AbortSignal,
  { tree = null, node, session }: ImageTarget,
  etag: string | null = null
): Promise<ImageRead | null> {
  if (source.type === "base64") {
    if (source.data.length > MAX_BASE64_CHARS || !IMAGE_TYPES.has(source.media_type))
      throw new Error(UNPREVIEWABLE)
    // A reader that gives up in the same task, as a remounting view does, stops the decode.
    await Promise.resolve()
    signal.throwIfAborted()
    const blob = new Blob([fromBase64(source.data)], {
      type: source.media_type
    })
    return { blob, etag: null }
  }
  const target = imageNode(source, { tree, node })
  const url = source.type === "media"
    ? sessionHint(mediaUrl(source.sha256, target), session, target)
    : sourceUrl(source, tree, node)
  return retryRead(signal, async (send) => {
    let response: Response
    try {
      response = await send(url, { signal, ...(etag !== null && { headers: { "If-None-Match": etag } }) })
    } catch (error) {
      if (error instanceof Refused && error.status === NOT_MODIFIED) return null
      throw error
    }
    const blob = await response.blob()
    if (!IMAGE_TYPES.has(blob.type.split(";")[0])) throw new Error(UNPREVIEWABLE)
    return { blob, etag: response.headers.get("ETag") }
  })
}

/** The bytes `source` names as an object URL, which the caller revokes. */
export async function sourceObjectUrl(
  source: MediaSource,
  signal: AbortSignal,
  tree: MediaWorktree | null = null,
  node?: NodeId
): Promise<string> {
  const response = await mediaRequest(sourceUrl(source, tree, node), { signal })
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

/** Saves what `url` serves under the name its reply gives, without reading
 * it into the page. */
export function downloadUrl(url: string) {
  const anchor = document.createElement("a")
  anchor.href = url
  anchor.download = ""
  anchor.click()
}
