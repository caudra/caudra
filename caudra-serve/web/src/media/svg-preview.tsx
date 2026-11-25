import { useEffect, useRef, useState } from "react"
import { RotateCwIcon } from "lucide-react"

import { mediaError, mediaRequest, svgDataUrl, svgFrameTicket } from "./client"
import { sourceUrl } from "@/media/source"
import { useMediaTarget, useMediaWorktree } from "./context"
import { Download } from "./download"
import { mediaKey, type FileMedia } from "@/media/model"
import { ZoomControls } from "./zoom-controls"

export default function SvgPreview({ item }: { item: FileMedia }) {
  const worktree = useMediaWorktree()
  const { node, instance } = useMediaTarget()
  const [url, setUrl] = useState("")
  const [error, setError] = useState("")
  const [reload, setReload] = useState(0)
  const [zoom, setZoom] = useState(1)
  const key = mediaKey(item)
  const source = useRef(item.source)
  source.current = item.source
  useEffect(() => {
    const controller = new AbortController()
    setUrl("")
    setError("")
    const shown = source.current
    const loaded =
      shown.type === "revision"
        ? mediaRequest(sourceUrl(shown, worktree(), node, instance), { signal: controller.signal })
            .then((response) => response.blob())
            .then(svgDataUrl)
        : svgFrameTicket(shown, controller.signal, worktree(), mediaRequest, node, instance)
    void loaded.then(
      (frameUrl) => {
        if (!controller.signal.aborted) setUrl(frameUrl)
      },
      (failure) => {
        if (!controller.signal.aborted) setError(mediaError(failure))
      }
    )
    return () => controller.abort()
  }, [key, worktree, reload, node, instance])
  return (
    <section className="flex min-h-0 flex-1 flex-col" aria-label="SVG preview">
      <div className="media-toolbar">
        <ZoomControls zoom={zoom} setZoom={setZoom} />
        <button
          className="media-action"
          aria-label="Reload preview"
          onClick={() => setReload((value) => value + 1)}
        >
          <RotateCwIcon className="size-4" />
        </button>
        <span className="flex-1" />
        <Download source={item.source} title={item.title} />
      </div>
      <div className="relative min-h-0 flex-1 overflow-auto bg-muted/30">
        {url && item.source.type === "revision" ? (
          <img
            className="absolute inset-0 h-full w-full origin-top-left object-contain"
            style={{ transform: `scale(${zoom})` }}
            alt={item.title}
            src={url}
          />
        ) : url ? (
          <iframe
            className="pointer-events-none absolute inset-0 h-full w-full origin-top-left border-0"
            style={{ transform: `scale(${zoom})` }}
            title={item.title}
            sandbox=""
            referrerPolicy="no-referrer"
            src={url}
          />
        ) : (
          <p className="media-placeholder" role="status">
            {error || "Loading SVG…"}
          </p>
        )}
      </div>
    </section>
  )
}
