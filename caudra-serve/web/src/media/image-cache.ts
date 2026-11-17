/** The longest edge an image is drawn at, so a huge one stays within a canvas's limits. */
const MAX_IMAGE_EDGE = 4096

export type DecodedImage = { blob: Blob; bitmap: ImageBitmap }
type Entry = { decoded: Promise<DecodedImage>; known?: DecodedImage; controller: AbortController }
export type ImageCache = ReturnType<typeof imageCache>

/** Images read and decoded, so the one a finger turns to shows at once. */
export function imageCache() {
  const entries = new Map<string, Entry>()
  const drop = (key: string) => {
    const entry = entries.get(key)
    entries.delete(key)
    entry?.controller.abort()
    entry?.known?.bitmap.close()
  }
  /** The image `key` names, read with `read` and decoded the first time. */
  const decoded = (key: string, read: (signal: AbortSignal) => Promise<Blob>): Promise<DecodedImage> => {
    const kept = entries.get(key)
    if (kept) return kept.decoded
    const controller = new AbortController()
    const entry: Entry = { controller, decoded: read(controller.signal).then(decode) }
    entry.decoded.then(
      (image) => {
        if (entries.get(key) === entry) entry.known = image
        else image.bitmap.close()
      },
      () => { if (entries.get(key) === entry) entries.delete(key) }
    )
    entries.set(key, entry)
    return entry.decoded
  }
  return {
    decoded,
    known: (key: string): DecodedImage | undefined => entries.get(key)?.known,
    /** Decodes `blob` as `key`'s image in place of the one kept, as when its file changed. */
    replace(key: string, blob: Blob): Promise<DecodedImage> {
      drop(key)
      return decoded(key, async () => blob)
    },
    /** Drops every image but the ones `keys` name: the one shown and those beside it. */
    keep(keys: string[]) {
      for (const key of [...entries.keys()]) if (!keys.includes(key)) drop(key)
    },
    /** Stops every read and frees every image, once nothing shows them. */
    forget() {
      for (const key of [...entries.keys()]) drop(key)
    }
  }
}

async function decode(blob: Blob): Promise<DecodedImage> {
  const bitmap = await createImageBitmap(blob)
  const scale = Math.min(1, MAX_IMAGE_EDGE / Math.max(bitmap.width, bitmap.height))
  if (scale === 1) return { blob, bitmap }
  try {
    const resized = await createImageBitmap(bitmap, {
      resizeWidth: Math.max(1, Math.round(bitmap.width * scale)),
      resizeHeight: Math.max(1, Math.round(bitmap.height * scale))
    })
    return { blob, bitmap: resized }
  } finally {
    bitmap.close()
  }
}

/** Draws `bitmap` on `canvas` at no more than `edge` pixels on its longest side. */
export function drawImage(canvas: HTMLCanvasElement, bitmap: ImageBitmap, edge = Infinity) {
  const scale = Math.min(1, edge / Math.max(bitmap.width, bitmap.height))
  canvas.width = Math.max(1, Math.round(bitmap.width * scale))
  canvas.height = Math.max(1, Math.round(bitmap.height * scale))
  canvas.getContext("2d")?.drawImage(bitmap, 0, 0, canvas.width, canvas.height)
}
