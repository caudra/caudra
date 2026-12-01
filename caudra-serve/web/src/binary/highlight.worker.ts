/// <reference lib="webworker" />
import { alignedFrame, highlight, type Alignment, type Frame, type Pixels, type Rect } from "./highlight"

declare const self: DedicatedWorkerGlobalScope

export type HighlightRequest = { old: ImageBitmap; next: ImageBitmap; alignment: Alignment }

/** `bitmap` drawn at `rect` in a transparent `frame`, as pixels. */
function pixels(bitmap: ImageBitmap, frame: Frame, rect: Rect): Pixels {
  const canvas = new OffscreenCanvas(frame.width, frame.height)
  const context = canvas.getContext("2d", { willReadFrequently: true })
  if (!context) throw new Error("The image could not be drawn.")
  context.drawImage(bitmap, rect.x, rect.y, rect.width, rect.height)
  bitmap.close()
  return { width: frame.width, height: frame.height, data: context.getImageData(0, 0, frame.width, frame.height).data }
}

self.onmessage = ({ data: { old, next, alignment } }: MessageEvent<HighlightRequest>) => {
  try {
    const frame = alignedFrame(old, next, alignment)
    self.postMessage({ highlight: highlight(pixels(old, frame, frame.old), pixels(next, frame, frame.new)) })
  } catch (error) {
    self.postMessage({ error: error instanceof Error ? error.message : String(error) })
  }
}
