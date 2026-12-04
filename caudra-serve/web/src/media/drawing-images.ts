import { dataBytes, pngStreams, type PngStream } from "@/drawing/image-size"
import type { DrawingScene, ImageFile } from "@/drawing/scene"

const PNG_TYPE = "image/png"
const ZLIB = "deflate"

/** Whether each image file decodes whole, by the scene's file. */
const checked = new WeakMap<ImageFile, boolean>()

/** The ids of the images of `scene` this browser does not decode whole: a PNG whose rows do not
 * inflate to the bytes its header declares, which browsers draw blank or in part without failing,
 * and any image `createImageBitmap` refuses or decodes to more pixels than the gate priced. One
 * image decodes at a time, and once for each file of a scene, so each step of a slide checks its
 * images once. */
export async function undecodedImages({ files, images }: Pick<DrawingScene, "files" | "images">): Promise<Set<string>> {
  const failed = new Set<string>()
  for (const [id, { size }] of images) {
    const file = files[id]
    const whole = (file && checked.get(file)) ?? (await decodes(file, size.width * size.height))
    if (file) checked.set(file, whole)
    if (!whole) failed.add(id)
  }
  return failed
}

async function decodes(file: ImageFile | undefined, pixels: number): Promise<boolean> {
  const bytes = file && dataBytes(file.dataURL)
  if (!file || !bytes) return false
  if (file.mimeType === PNG_TYPE) {
    const streams = pngStreams(bytes)
    if (streams === null) return false
    for (const stream of streams) if (!(await inflatesWhole(stream))) return false
  }
  try {
    const bitmap = await createImageBitmap(new Blob([bytes], { type: file.mimeType }))
    const within = bitmap.width * bitmap.height <= pixels
    bitmap.close()
    return within
  } catch {
    return false
  }
}

/** Whether `stream` inflates to exactly the bytes it must. Its parts join first: a blob of many
 * small parts builds slowly in Firefox. */
async function inflatesWhole({ parts, inflated }: PngStream): Promise<boolean> {
  const joined = new Uint8Array(parts.reduce((sum, part) => sum + part.length, 0))
  let offset = 0
  for (const part of parts) {
    joined.set(part, offset)
    offset += part.length
  }
  const reader = new Blob([joined]).stream().pipeThrough(new DecompressionStream(ZLIB)).getReader()
  let length = 0
  try {
    for (let read = await reader.read(); !read.done; read = await reader.read()) {
      length += read.value.byteLength
      if (length > inflated) return false
    }
    return length === inflated
  } catch {
    return false
  } finally {
    reader.cancel().catch(() => undefined)
  }
}
