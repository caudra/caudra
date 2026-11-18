import { z } from "zod"
import type { BinarySideName, BinarySource } from "#web/binary/source"
import { mediaRequest } from "#web/media/client"
import { previewKind } from "@/media/model"
import { MEDIA_UNAVAILABLE } from "#web/media/remote"
import type { ChangedFile, fileRevisionsSchema, RequestRef } from "@/integrations/schema"

const TICKET_CACHE_MS = 5 * 60 * 1000
const MEDIA_SUBTYPES: Record<string, string> = { jpg: "jpeg", mp3: "mpeg", m4a: "mp4", oga: "ogg", opus: "ogg", mov: "quicktime", ogv: "ogg", m4v: "mp4" }
const ticketSchema = z.object({ ticket: z.string().regex(/^\/remote-media\/[A-Za-z0-9_-][A-Za-z0-9_.-]*$/) })
type Revisions = z.infer<typeof fileRevisionsSchema>

/** Scoped to one file at one request head; FileRow remounts when the head changes. */
export function integrationBinarySource({ host, repo, number }: RequestRef, file: ChangedFile, revisions: Revisions | null): BinarySource {
  const tickets = new Map<BinarySideName, { path: string; expires: number }>()
  const preview = previewKind({ filename: file.path })
  const extension = file.path.split(".").at(-1)!.toLowerCase()
  const kind = preview === "svg" ? "image/svg+xml" : preview === "pdf" ? "application/pdf"
    : preview === "image" || preview === "audio" || preview === "video" ? `${preview}/${MEDIA_SUBTYPES[extension] ?? extension}` : "application/octet-stream"
  const present = (side: BinarySideName) => side === "old" ? file.status !== "added" : file.status !== "removed"
  const ticket = async (side: BinarySideName, signal: AbortSignal) => {
    signal.throwIfAborted()
    if (!present(side)) throw new Error(MEDIA_UNAVAILABLE)
    const cached = tickets.get(side)
    if (cached && cached.expires > Date.now()) return cached.path
    const response = await mediaRequest("/api/remote-media/tickets", {
      method: "POST", signal, redirect: "error", headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ source: { kind: "revision", host, repo, number, path: file.path, side } }),
    })
    const { ticket: path } = ticketSchema.parse(await response.json())
    tickets.set(side, { path, expires: Date.now() + TICKET_CACHE_MS })
    return path
  }
  const fetchRange = async (side: BinarySideName, range: string, signal: AbortSignal) => {
    for (let attempt = 0; attempt < 2; attempt++) {
      const path = await ticket(side, signal)
      const response = await fetch(path, { signal, redirect: "error", headers: { Range: range } })
      if (response.status === 200 || response.status === 206) return { path, response }
      await response.body?.cancel()
      if (response.status !== 404 || attempt !== 0) throw new Error(MEDIA_UNAVAILABLE)
      tickets.delete(side)
    }
    throw new Error(MEDIA_UNAVAILABLE)
  }
  return {
    path: file.path,
    firstDifference: null,
    side: side => present(side) ? { size: (side === "old" ? revisions?.old_size : revisions?.new_size) ?? null, kind } : null,
    async url(side, signal) {
      const { path, response } = await fetchRange(side, "bytes=0-0", signal)
      await response.body?.cancel()
      return path
    },
    async read(side, offset, length, signal) {
      if (length === 0) return new Uint8Array()
      const { response } = await fetchRange(side, `bytes=${offset}-${offset + length - 1}`, signal)
      const bytes = new Uint8Array(await response.arrayBuffer())
      return response.status === 200 ? bytes.slice(offset, offset + length) : bytes
    },
  }
}
