import type { Dispatch, SetStateAction } from "react"
import { MinusIcon, PlusIcon } from "lucide-react"

const MAX_ZOOM = 8
const ZOOM_STEP = 1.25
const ZOOM_OUT = "Zoom out"
const ZOOM_IN = "Zoom in"
const FIT = "Fit"

/** Zoom out, the zoom in percent, zoom in, and Fit, for a picture shown `zoom` times the size that
 * fits its box. */
export function ZoomControls({ zoom, setZoom }: { zoom: number; setZoom: Dispatch<SetStateAction<number>> }) {
  return (
    <>
      <button
        className="media-action"
        aria-label={ZOOM_OUT}
        disabled={zoom <= 1}
        onClick={() => setZoom((value) => Math.max(1, value / ZOOM_STEP))}
      >
        <MinusIcon className="size-4" />
      </button>
      <span className="text-xs tabular-nums">{Math.round(zoom * 100)}%</span>
      <button
        className="media-action"
        aria-label={ZOOM_IN}
        disabled={zoom >= MAX_ZOOM}
        onClick={() => setZoom((value) => Math.min(MAX_ZOOM, value * ZOOM_STEP))}
      >
        <PlusIcon className="size-4" />
      </button>
      <button className="media-action" onClick={() => setZoom(1)}>
        {FIT}
      </button>
    </>
  )
}
