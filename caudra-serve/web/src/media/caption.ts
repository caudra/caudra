import type { StoredMedia } from "@/media/schema"

/** What `view_image` captions an image with: `[image: <path> <size> <w>x<h><note>]`,
 * the note a run of `, …` parts. The path may hold spaces, so the match reads from the end. */
const CAPTION = /^\[image: (.+) (\d+(?:\.\d+)?)(KB|MB) (\d+)x(\d+)((?:, [^,]+)*)\]$/
const DIMENSIONS = /(\d+)x(\d+)/g
/** The sentences `image_generate` writes for the model alone: where it saved
 * the file, which the caption shows, and the hint to view it. */
const SAVED_TO = /^Generated image saved to .+?\.(\s|$)/
const VIEW_HINT = "Call view_image on it to see the result."
const SPACES = /\s+/g
const KIB = 1024
const MIB = KIB * KIB
const SEPARATOR = " · "

export type ParsedCaption = { path: string; size: string; width: number; height: number; note: string }
export type CaptionLine = { line: string; path: string | null }

export function parseImageCaption(text: string): ParsedCaption | null {
  const match = CAPTION.exec(text)
  if (!match) return null
  const [, path, amount, unit, width, height, note] = match
  return { path, size: `${amount} ${unit}`, width: Number(width), height: Number(height), note }
}

/** A byte count as the terminal's image captions state it. */
export function imageSize(bytes: number): string {
  return bytes < MIB ? `${Math.ceil(bytes / KIB)} KB` : `${(bytes / MIB).toFixed(1)} MB`
}

/** What a saved image's text says beyond where the file went, such as who
 * drew it and what the backend did not honour. Null when nothing is left. */
export function savedImageNote(text: string): string | null {
  return text.replace(SAVED_TO, "").replace(VIEW_HINT, "").replace(SPACES, " ").trim() || null
}

const times = (text: string) => text.replace(DIMENSIONS, "$1×$2")

/** One muted line for an image: its file name, size on screen and in bytes,
 * and how it was changed, from what the store says of it, else from its
 * caption. `path` is the file the call named. Null when neither says
 * anything of the image, so the caller shows `text` as it is. */
export function captionLine({
  text,
  stored,
  path
}: {
  text: string
  stored?: StoredMedia
  path?: string
}): CaptionLine | null {
  const parsed = parseImageCaption(text)
  const width = stored?.width ?? parsed?.width
  const height = stored?.height ?? parsed?.height
  const size = stored ? imageSize(stored.bytes) : parsed?.size
  if (!size && !(width && height)) return null
  const full = path || parsed?.path || null
  const name = full?.split(/[\\/]/).at(-1) || (parsed ? null : text.trim() || null)
  const line = [name, width && height ? `${width}×${height}` : null, size]
    .filter((part) => part)
    .join(SEPARATOR)
  return { line: line + times(parsed?.note ?? ""), path: full }
}
