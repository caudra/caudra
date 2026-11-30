/// <reference lib="webworker" />
import { engine } from "@ironcalc/wasm/wasm.js?engine"

import { errorMessage } from "@/lib/error-message"
import { compareWorkbooks } from "./sheet-read"

declare const self: DedicatedWorkerGlobalScope

/** Both sides of a workbook's diff in the engine's encoding, null for a side without the file, and
 * the engine compiled once by the page. */
export type SheetCompareRequest = { module: WebAssembly.Module; old: Uint8Array | null; next: Uint8Array | null; language: string }

self.onmessage = async ({ data: { module, old, next, language } }: MessageEvent<SheetCompareRequest>) => {
  try {
    const glue = engine()
    await glue.default({ module_or_path: module })
    self.postMessage({ diffs: compareWorkbooks(bytes => glue.Model.fromBytes(bytes, language), old, next) })
  } catch (error) {
    self.postMessage({ error: errorMessage(error) })
  }
}
