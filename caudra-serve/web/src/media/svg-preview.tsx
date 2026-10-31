import { useMemo, useState } from "react"
import { getNonce } from "get-nonce"
import { MinusIcon, PlusIcon } from "lucide-react"

import { Download } from "./download"
import type { FileMedia } from "./model"
import { usePreviewText } from "./resource"
import { svgDocument } from "./svg"

const MAX_ZOOM = 8
const ZOOM_STEP = 1.25

export default function SvgPreview({ item, contents }: { item: FileMedia; contents?: string }) {
  const { text, truncated, error } = usePreviewText(item, contents)
  const [zoom, setZoom] = useState(1)
  const result = useMemo(() => {
    if (text === undefined) return null
    if (truncated)
      return {
        error: "This SVG exceeds the 2 MiB preview limit. Download it to view the whole image."
      }
    try {
      return { document: svgDocument(text, getNonce() ?? "", zoom) }
    } catch (error) {
      return { error: error instanceof Error ? error.message : "Could not preview this SVG." }
    }
  }, [text, truncated, zoom])
  return (
    <section className="flex min-h-0 flex-1 flex-col" aria-label="SVG preview">
      <div className="media-toolbar">
        <button
          className="media-action"
          aria-label="Zoom out"
          disabled={zoom <= 1}
          onClick={() => setZoom((value) => Math.max(1, value / ZOOM_STEP))}
        >
          <MinusIcon className="size-4" />
        </button>
        <span className="text-xs tabular-nums">{Math.round(zoom * 100)}%</span>
        <button
          className="media-action"
          aria-label="Zoom in"
          disabled={zoom >= MAX_ZOOM}
          onClick={() => setZoom((value) => Math.min(MAX_ZOOM, value * ZOOM_STEP))}
        >
          <PlusIcon className="size-4" />
        </button>
        <button className="media-action" onClick={() => setZoom(1)}>
          Fit
        </button>
        <span className="flex-1" />
        <Download source={item.source} title={item.title} contents={contents} />
      </div>
      <div className="relative min-h-0 flex-1 bg-muted/30">
        {result?.document ? (
          <iframe
            className="pointer-events-none absolute inset-0 h-full w-full border-0"
            title={item.title}
            sandbox=""
            referrerPolicy="no-referrer"
            srcDoc={result.document}
          />
        ) : (
          <p className="media-placeholder" role="status">
            {error ?? result?.error ?? "Loading SVG…"}
          </p>
        )}
      </div>
      <p className="shrink-0 border-t px-3 py-2 text-xs text-muted-foreground">
        The preview omits scripts, inline styles, stylesheets, embedded HTML, and external images.
      </p>
    </section>
  )
}
