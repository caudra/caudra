import { Refused, type Send } from "@/lib/api"
import type { NodeId } from "@/lib/node"
import type { DrawingMedia } from "@/media/model"
import { mediaHashSchema } from "@/media/schema"
import { SESSION_FIELD, sourceUrl, type MediaWorktree } from "@/media/source"
import { DRAWING_LIMITS } from "./limits"

/** The header a worktree file read carries the SHA-256 of the bytes it read in. */
export const CONTENT_HASH_HEADER = "x-caudra-content-hash"
export const NOT_TEXT = "This drawing is not UTF-8 text."
export const TOO_LARGE_FILE = `This drawing is over the ${DRAWING_LIMITS.bytes / 1024 / 1024} MiB limit.`
const NO_REVISION_DRAWING = "A drawing in a revision does not open in the viewer."
const NOT_FOUND = 404

/** Where a drawing is read from: the worktree its file paths resolve in, the node and instance,
 * and the root session that shows a stored version. */
export interface DrawingTarget {
  tree: MediaWorktree | null
  node?: NodeId
  instance?: string
  session?: string
}

/** A drawing file's text, its size in bytes, and the SHA-256 of those bytes. */
export interface DrawingFile {
  text: string
  bytes: number
  hash: string
}

/** The drawing file `item` shows: a version a `drawing` call stored, or a worktree file as it is
 * now. A stored version no saved session names yet, as while the snippet that wrote it still runs,
 * is read from its file instead, while the file still holds that version. */
export async function readDrawing(item: DrawingMedia, target: DrawingTarget, send: Send, signal?: AbortSignal): Promise<DrawingFile> {
  const { source } = item
  if (source.type === "revision") throw new Error(NO_REVISION_DRAWING)
  if (source.type === "file") {
    const response = await send(sourceUrl(source, target.tree, target.node, target.instance), { signal })
    return drawingFile(response, mediaHashSchema.parse(response.headers.get(CONTENT_HASH_HEADER)))
  }
  const url = sourceUrl(source, target.tree, target.node, target.instance)
  const stored = target.session ? `${url}${url.includes("?") ? "&" : "?"}${new URLSearchParams({ [SESSION_FIELD]: target.session })}` : url
  try {
    return await drawingFile(await send(stored, { signal }), source.sha256)
  } catch (error) {
    const file = error instanceof Refused && error.status === NOT_FOUND ? await fileVersion(item, target, send, signal).catch(() => null) : null
    if (file === null) throw error
    return file
  }
}

/** The file the stored version `item` names was written to, or null once it holds another. */
async function fileVersion({ source, path }: DrawingMedia, target: DrawingTarget, send: Send, signal?: AbortSignal): Promise<DrawingFile | null> {
  if (source.type !== "media" || path === undefined) return null
  const file = { type: "file" as const, path, node: source.node, instance: source.instance }
  const response = await send(sourceUrl(file, target.tree, target.node, target.instance), { signal })
  if (response.headers.get(CONTENT_HASH_HEADER) === source.sha256) return drawingFile(response, source.sha256)
  await response.body?.cancel()
  return null
}

/** The drawing file `response` holds, read no further than the drawing limit. A leading byte order
 * mark stays in its text, so the drawing refuses to open as the `drawing` module refuses it. */
async function drawingFile(response: Response, hash: string): Promise<DrawingFile> {
  const bytes = await bodyWithin(response, DRAWING_LIMITS.bytes)
  if (bytes === null) throw new Error(TOO_LARGE_FILE)
  let text: string
  try {
    text = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes)
  } catch {
    throw new Error(NOT_TEXT)
  }
  return { text, bytes: bytes.byteLength, hash }
}

/** The body of `response`, or null once it runs past `limit` bytes, where the read stops. */
async function bodyWithin(response: Response, limit: number): Promise<Uint8Array | null> {
  const reader = response.body?.getReader()
  if (!reader) return new Uint8Array(0)
  const chunks: Uint8Array[] = []
  let length = 0
  try {
    for (let read = await reader.read(); !read.done; read = await reader.read()) {
      length += read.value.byteLength
      if (length > limit) return null
      chunks.push(read.value)
    }
  } finally {
    void reader.cancel()
  }
  const bytes = new Uint8Array(length)
  let offset = 0
  for (const chunk of chunks) {
    bytes.set(chunk, offset)
    offset += chunk.byteLength
  }
  return bytes
}
