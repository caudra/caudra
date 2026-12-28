import { useEffect, useRef, useState } from "react"
import { DownloadIcon } from "lucide-react"

import { downloadBlob, downloadFile, mediaError, mediaRequest } from "./client"
import { sourceUrl } from "@/media/source"
import { useMediaTarget, useMediaWorktree } from "./context"
import type { MediaSource } from "@/media/model"
import { boundedBlob, DOWNLOAD_BYTES } from "./resource"

/** Saves what `source` names, or `contents` in its place, under the last part of `title`, and tells
 * `failed` why it could not. */
export function useDownload({ source, title, contents, failed }: { source: MediaSource; title: string; contents?: string; failed: (message: string) => void }) {
  const worktree = useMediaWorktree()
  const { node } = useMediaTarget()
  const pending = useRef<AbortController | null>(null)
  const [busy, setBusy] = useState(false)
  useEffect(() => () => pending.current?.abort(), [])
  const download = () => {
    const controller = new AbortController()
    pending.current = controller
    setBusy(true)
    void (async () => {
      if (contents === undefined && source.type === "file")
        return downloadFile(source, worktree(), node, controller.signal)
      const result =
        contents === undefined
          ? await boundedBlob(
              await mediaRequest(sourceUrl(source, worktree(), node), {
                signal: controller.signal
              }),
              DOWNLOAD_BYTES
            )
          : { blob: new Blob([contents]), truncated: false }
      if (result.truncated)
        throw new Error("This file exceeds the 64 MiB browser download limit.")
      if (!controller.signal.aborted)
        downloadBlob(result.blob, title.split("/").at(-1) || "download")
    })()
      .catch((error) => {
        if (!controller.signal.aborted) failed(mediaError(error))
      })
      .finally(() => {
        if (!controller.signal.aborted) setBusy(false)
      })
  }
  return { busy, download }
}

export function Download(props: { source: MediaSource; title: string; contents?: string }) {
  const [error, setError] = useState("")
  const { busy, download } = useDownload({ ...props, failed: setError })
  return (
    <>
      <button
        className="media-action"
        disabled={busy}
        onClick={() => {
          setError("")
          download()
        }}
      >
        <DownloadIcon className="size-4" />
        {busy ? "Downloading…" : "Download"}
      </button>
      {error && (
        <span role="status" className="text-xs text-destructive">
          {error}
        </span>
      )}
    </>
  )
}
