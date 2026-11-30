import { alignedFrame, MAX_HIGHLIGHT_PIXELS, type Alignment, type Highlight, type Size } from "./highlight"
import type { HighlightRequest } from "./highlight.worker"

export const NO_PIXEL_COMPARE = "This browser can't compare the pixels of images."
export const tooManyPixels = (pixels: number) =>
  `Highlight compares at most ${MAX_HIGHLIGHT_PIXELS.toLocaleString("en-US")} pixels, and these images span ${pixels.toLocaleString("en-US")}.`

/** Why `old` and `next`, aligned so, are past what Highlight compares, or null when they are not. */
export function highlightRefusal(old: Size, next: Size, alignment: Alignment): string | null {
  const frame = alignedFrame(old, next, alignment)
  const pixels = frame.width * frame.height
  if (pixels > MAX_HIGHLIGHT_PIXELS) return tooManyPixels(pixels)
  return typeof Worker === "undefined" || typeof OffscreenCanvas === "undefined" || typeof createImageBitmap === "undefined" ? NO_PIXEL_COMPARE : null
}

/** The regions where the drawn images `old` and `next` differ, compared off the page's thread. */
export async function highlightImages(old: CanvasImageSource, next: CanvasImageSource, alignment: Alignment, signal: AbortSignal): Promise<Highlight> {
  const bitmaps = await Promise.all([createImageBitmap(old), createImageBitmap(next)])
  if (signal.aborted) {
    for (const bitmap of bitmaps) bitmap.close()
    signal.throwIfAborted()
  }
  const worker = new Worker(new URL("./highlight.worker.ts", import.meta.url), { type: "module" })
  try {
    return await new Promise<Highlight>((resolve, reject) => {
      signal.addEventListener("abort", () => reject(signal.reason), { once: true })
      worker.onmessage = ({ data }: MessageEvent<{ highlight: Highlight } | { error: string }>) =>
        "highlight" in data ? resolve(data.highlight) : reject(new Error(data.error))
      worker.onerror = event => reject(new Error(event.message || NO_PIXEL_COMPARE))
      const request: HighlightRequest = { old: bitmaps[0], next: bitmaps[1], alignment }
      worker.postMessage(request, bitmaps)
    })
  } finally {
    worker.terminate()
  }
}
