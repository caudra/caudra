/// <reference lib="webworker" />
import { compareTexts } from "@/drawing/compare"
import { errorMessage } from "@/lib/error-message"

declare const self: DedicatedWorkerGlobalScope

/** Both sides of a drawing's diff as text, null for a side without the file, and the words that
 * name each side in a reason. */
export type DrawingCompareRequest = { old: string | null; next: string | null; labels: { old: string; new: string } }

self.onmessage = ({ data: { old, next, labels } }: MessageEvent<DrawingCompareRequest>) => {
  try {
    self.postMessage({ changes: compareTexts(old, next, labels) })
  } catch (error) {
    self.postMessage({ error: errorMessage(error) })
  }
}
