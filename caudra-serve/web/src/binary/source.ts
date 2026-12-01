import type { MediaSource } from "@/media/model"

export type BinarySideName = "old" | "new"
/** What a side holds, without its bytes: `kind` is the content type its bytes sniff as, and
 * a null `size` one nothing could find out, whose bytes are not read. */
export type BinarySideInfo = { size: number | null; kind: string; hash?: string }

/** Where a binary diff reads its two sides from, whatever serves them. */
export type BinarySource = {
  path: string
  /** The first byte offset where the sides differ, null when they match or one is absent. */
  firstDifference?: number | null
  /** The side's description, null where the file is absent. */
  side(side: BinarySideName): BinarySideInfo | null
  /** A URL of the side's bytes. A `blob:` URL is the caller's to revoke. */
  url(side: BinarySideName, signal: AbortSignal): Promise<string>
  /** `length` bytes of the side from `offset`. */
  read?(side: BinarySideName, offset: number, length: number, signal: AbortSignal): Promise<Uint8Array>
  /** The side as media, for a viewer the diff does not draw itself, such as a PDF's. */
  media?(side: BinarySideName): MediaSource
}

export const SIDES: readonly BinarySideName[] = ["old", "new"]
/** A view of the sides' bytes, which scrolls on its own: it fills a pane that has a height,
 * and stays a usable size in one that grows with its content. */
export const PANE = "flex min-h-96 max-h-[80dvh] flex-1 flex-col"

/** Every byte of `side`: read whole where the source reads ranges, else fetched from its URL. */
export async function sideBytes(source: BinarySource, side: BinarySideName, signal: AbortSignal): Promise<Uint8Array<ArrayBuffer>> {
  const size = source.side(side)?.size
  if (source.read && size != null) return new Uint8Array(await source.read(side, 0, size, signal))
  const url = await source.url(side, signal)
  try {
    return new Uint8Array(await (await fetch(url, { signal })).arrayBuffer())
  } finally {
    if (url.startsWith("blob:")) URL.revokeObjectURL(url)
  }
}
