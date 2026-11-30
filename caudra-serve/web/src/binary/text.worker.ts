/// <reference lib="webworker" />
import { errorMessage } from "@/lib/error-message"
import { comparedText, type TextRequest } from "./text-diff"

declare const self: DedicatedWorkerGlobalScope

self.onmessage = ({ data }: MessageEvent<TextRequest>) => {
  try {
    self.postMessage(comparedText(data))
  } catch (error) {
    self.postMessage({ error: errorMessage(error) })
  }
}
