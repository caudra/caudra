import { useContext, useEffect, useEffectEvent, useLayoutEffect, useRef, useState, type ReactNode } from "react"
import { RotateCwIcon } from "lucide-react"

import { FollowOutput } from "#web/chat/follow-output"
import { artifactFileName } from "@/media/artifacts"
import { mediaError, mediaRequest, svgDataUrl, svgFrameTicket, UNAVAILABLE } from "./client"
import { sourceUrl } from "@/media/source"
import { useMediaSession, useMediaTarget, useMediaWorktree } from "./context"
import { Download } from "./download"
import { mediaKey, type FileMedia } from "@/media/model"
import { ZoomControls } from "./zoom-controls"

export default function SvgPreview({ item, inlineActions }: { item: FileMedia; inlineActions?: ReactNode }) {
  const worktree = useMediaWorktree()
  const { node } = useMediaTarget()
  const session = useMediaSession()
  const [url, setUrl] = useState("")
  const [error, setError] = useState("")
  const [reload, setReload] = useState(0)
  const [zoom, setZoom] = useState(1)
  const key = mediaKey(item)
  const follow = useContext(FollowOutput)
  const viewBox = inlineActions && item.render?.view_box
  const ratio = viewBox ? viewBox[2] / viewBox[3] : null
  useLayoutEffect(follow, [follow, ratio])
  const source = useRef(item.source)
  source.current = item.source
  useEffect(() => {
    const controller = new AbortController()
    setUrl("")
    setError("")
    const shown = source.current
    const loaded =
      shown.type === "revision"
        ? mediaRequest(sourceUrl(shown, worktree(), node), { signal: controller.signal })
            .then((response) => response.blob())
            .then(svgDataUrl)
        : svgFrameTicket(shown, controller.signal, worktree(), mediaRequest, node, session)
    void loaded.then(
      (frameUrl) => {
        if (!controller.signal.aborted) setUrl(frameUrl)
      },
      (failure) => {
        if (!controller.signal.aborted) setError(mediaError(failure))
      }
    )
    return () => controller.abort()
  }, [key, worktree, reload, node, session])
  const retryUnavailable = useEffectEvent(() => {
    if (error === UNAVAILABLE) setReload((value) => value + 1)
  })
  useEffect(() => retryUnavailable(), [item])
  return (
    <section className="flex min-h-0 flex-1 flex-col" aria-label="SVG preview">
      <div className="media-toolbar">
        {inlineActions && <span className="media-html-title min-w-0 flex-auto truncate text-sm" title={item.title}>{item.title}</span>}
        <ZoomControls zoom={zoom} setZoom={setZoom} />
        <button
          className="media-action"
          aria-label="Reload preview"
          onClick={() => setReload((value) => value + 1)}
        >
          <RotateCwIcon className="size-4" />
        </button>
        <span className="flex-1" />
        {inlineActions ?? <Download source={item.source} title={item.render ? artifactFileName(item) : item.title} />}
      </div>
      <div
        className={`relative overflow-auto bg-muted/30 ${ratio === null ? "min-h-0 flex-1" : "max-h-[70dvh] min-h-12 w-full"}`}
        style={ratio === null ? undefined : { aspectRatio: Math.max(0.001, Math.min(1000, ratio)) }}
      >
        {url && item.source.type === "revision" ? (
          <img
            className="absolute inset-0 h-full w-full origin-top-left object-contain"
            style={{ transform: `scale(${zoom})` }}
            alt={item.title}
            src={url}
          />
        ) : url ? (
          <iframe
            className="pointer-events-none absolute inset-0 h-full w-full origin-top-left border-0 scheme-light dark:scheme-dark"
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
