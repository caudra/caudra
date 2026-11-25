import { useEffect, useRef, useState } from "react"
import { DownloadIcon } from "lucide-react"

import { downloadBlob, downloadFile, mediaError, mediaRequest } from "./client"
import { sourceUrl } from "@/media/source"
import { useMediaTarget, useMediaWorktree } from "./context"
import type { MediaSource } from "@/media/model"
import { boundedBlob, DOWNLOAD_BYTES } from "./resource"

export function Download({
  source,
  title,
  contents
}: {
  source: MediaSource
  title: string
  contents?: string
}) {
  const worktree = useMediaWorktree()
  const { node, instance } = useMediaTarget()
  const pending = useRef<AbortController | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
  useEffect(() => () => pending.current?.abort(), [])
  return (
    <>
      <button
        className="media-action"
        disabled={busy}
        onClick={() => {
          const controller = new AbortController()
          pending.current = controller
          setBusy(true)
          setError("")
          void (async () => {
            if (contents === undefined && source.type === "file")
              return downloadFile(source, worktree(), node, instance, controller.signal)
            const result =
              contents === undefined
                ? await boundedBlob(
                    await mediaRequest(sourceUrl(source, worktree(), node, instance), {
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
              if (!controller.signal.aborted) setError(mediaError(error))
            })
            .finally(() => {
              if (!controller.signal.aborted) setBusy(false)
            })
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
