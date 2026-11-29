import { useEffect, useMemo, useState } from "react"

import { mediaError, mediaRequest } from "./client"
import { sourceUrl } from "@/media/source"
import { useMediaTarget, useMediaWorktree } from "./context"
import { mediaKey, type FileMedia } from "@/media/model"

export const TEXT_PREVIEW_BYTES = 2 * 1024 * 1024
export const DOWNLOAD_BYTES = 64 * 1024 * 1024
export const TEXT_CUT = "Showing the first 2 MiB. Download to read the whole file."

export async function boundedBlob(
  response: Response,
  limit: number
): Promise<{ blob: Blob; truncated: boolean }> {
  const reader = response.body?.getReader()
  if (!reader) throw new Error("The file response has no body.")
  const chunks: Uint8Array<ArrayBuffer>[] = []
  let length = 0
  let truncated = false
  try {
    while (true) {
      const { done, value } = await reader.read()
      if (done) break
      const remaining = limit - length
      if (value.length > remaining) {
        chunks.push(value.slice(0, remaining))
        truncated = true
        break
      }
      chunks.push(new Uint8Array(value))
      length += value.length
    }
  } finally {
    await reader.cancel()
    reader.releaseLock()
  }
  return { blob: new Blob(chunks, { type: response.headers.get("content-type") ?? "" }), truncated }
}

/** The first `TEXT_PREVIEW_BYTES` of `contents`, and whether that leaves some out. */
export function textStart(contents: string): { text: string; truncated: boolean } {
  const bytes = new TextEncoder().encode(contents.slice(0, TEXT_PREVIEW_BYTES))
  return {
    text: new TextDecoder().decode(bytes.subarray(0, TEXT_PREVIEW_BYTES)),
    truncated: contents.length > TEXT_PREVIEW_BYTES || bytes.length > TEXT_PREVIEW_BYTES
  }
}

export function usePreviewText(
  item: FileMedia,
  contents?: string
): { text?: string; truncated?: boolean; error?: string } {
  const worktree = useMediaWorktree()
  const { node, instance } = useMediaTarget()
  const key = mediaKey(item)
  const [state, setState] = useState<{
    key: string
    text?: string
    truncated?: boolean
    error?: string
  } | null>(null)
  const draft = useMemo(() => (contents === undefined ? null : textStart(contents)), [contents])
  const source = item.source
  useEffect(() => {
    if (contents !== undefined) return
    const controller = new AbortController()
    void (async () => {
      const response = await mediaRequest(sourceUrl(source, worktree(), node, instance), {
        signal: controller.signal
      })
      const { blob, truncated } = await boundedBlob(response, TEXT_PREVIEW_BYTES)
      const text = await blob.text()
      if (!controller.signal.aborted) setState({ key, text, truncated })
    })().catch((error) => {
      if (!controller.signal.aborted) setState({ key, error: mediaError(error) })
    })
    return () => controller.abort()
  }, [key, contents, worktree, node, instance])
  if (draft) return draft
  return state?.key === key ? state : {}
}
