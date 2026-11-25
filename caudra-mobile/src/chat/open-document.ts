import { Directory, File } from "expo-file-system"

import { randomId } from "@/lib/random-id"
import type { MediaItem } from "@/media/model"
import { previewDirectory } from "~/servers/server-files"

const DOCUMENT_TYPES = { csv: "text/csv", tsv: "text/tab-separated-values", markdown: "text/markdown", html: "text/plain", svg: "text/plain", pdf: "application/pdf", sheet: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", drawing: "text/plain" }

/** Only the private copy goes to the viewer, never the server URL or token. */
export async function openDocument(serverId: string, response: Response, item: Exclude<MediaItem, { kind: "image" }>, signal: AbortSignal) {
  if (signal.aborted) return
  const root = previewDirectory(serverId)
  if (root.exists) root.delete()
  const dir = new Directory(root, randomId())
  const name = item.title.split(/[\\/]/).pop()?.replace(/[^\p{L}\p{N}._ -]/gu, "_").replace(/^\.+/, "").slice(-100) || item.kind
  const plain = item.kind === "html" || item.kind === "svg" || item.kind === "drawing"
  const file = new File(dir, plain ? `${name}.txt` : name)
  dir.create({ intermediates: true })
  try {
    file.create()
    if (response.body) await response.body.pipeTo(file.writableStream(), { signal })
    else await file.write(new Uint8Array(await response.arrayBuffer()))
    signal.throwIfAborted()
    const type = response.headers.get("Content-Type")?.split(";")[0]?.trim().toLowerCase()
    const mimeType = item.kind === "audio" || item.kind === "video"
      ? type?.startsWith(`${item.kind}/`) ? type : undefined
      : DOCUMENT_TYPES[item.kind]
    await file.preview({ title: item.title, mimeType })
  } catch (error) {
    if (dir.exists) dir.delete()
    throw error
  }
}
