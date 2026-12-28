import { getDocument, GlobalWorkerOptions, type PDFDocumentLoadingTask } from "pdfjs-dist"
import workerUrl from "pdfjs-dist/build/pdf.worker.min.mjs?url"

import { fromBase64 } from "@/lib/base64"
import type { NodeId } from "@/lib/node"
import type { MediaSource } from "@/media/model"
import type { MediaWorktree } from "@/media/source"
import { DEVICE_TOKEN } from "@/store/shell"
import { rangedUrl } from "./client"

GlobalWorkerOptions.workerSrc = workerUrl
export const PDF_LOCKED = "This PDF is password-protected. Download it to open it in a PDF reader."
const RANGE_CHUNK_BYTES = 64 * 1024
/** A worktree file's ranges are larger, since each pays for an admission and a path check on the
 * server. */
const FILE_RANGE_CHUNK_BYTES = 256 * 1024
const PDF_UNDRAWN = "The first page could not be drawn."
const PNG = "image/png"

export type PdfTarget = { tree: MediaWorktree | null; node: NodeId }

/** A copy of `data`'s bytes, which pdf.js may take from this thread. */
export function pdfBytes(data: string | Uint8Array<ArrayBuffer>) {
  return typeof data === "string" ? fromBase64(data) : data.slice()
}

/** Starts opening a PDF from the bytes given, or from what `pdf` names in ranges. */
export async function openPdf(pdf: MediaSource | string | Uint8Array<ArrayBuffer>, { tree, node }: PdfTarget, signal: AbortSignal): Promise<PDFDocumentLoadingTask> {
  const token = localStorage.getItem(DEVICE_TOKEN)
  const source = typeof pdf === "string" || pdf instanceof Uint8Array ? null : pdf
  const bytes = source
    ? {
        url: await rangedUrl(source, signal, tree, node),
        httpHeaders: token ? { Authorization: `Bearer ${token}` } : {},
        withCredentials: false
      }
    : { data: pdfBytes(pdf as string | Uint8Array<ArrayBuffer>) }
  signal.throwIfAborted()
  return getDocument({
    ...bytes,
    disableStream: true,
    disableAutoFetch: true,
    rangeChunkSize: source?.type === "file" ? FILE_RANGE_CHUNK_BYTES : RANGE_CHUNK_BYTES,
    disableFontFace: true,
    useSystemFonts: true,
    useWasm: false
  })
}

/** A PNG of the first page of the PDF `source` names, `width` pixels wide. */
export async function firstPagePicture(source: MediaSource, target: PdfTarget, width: number, signal: AbortSignal): Promise<Blob> {
  const task = await openPdf(source, target, signal)
  try {
    const locked = new Promise<never>((_, reject) => {
      task.onPassword = () => reject(new Error(PDF_LOCKED))
    })
    const page = await (await Promise.race([task.promise, locked])).getPage(1)
    const viewport = page.getViewport({ scale: width / page.getViewport({ scale: 1 }).width })
    const canvas = document.createElement("canvas")
    canvas.width = Math.floor(viewport.width)
    canvas.height = Math.floor(viewport.height)
    await page.render({ canvas, viewport }).promise
    return await new Promise((resolve, reject) => canvas.toBlob((blob) => (blob ? resolve(blob) : reject(new Error(PDF_UNDRAWN))), PNG))
  } finally {
    void task.destroy()
  }
}
