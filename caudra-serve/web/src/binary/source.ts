import type { MediaSource } from "@/media/model"

export type BinarySideName = "old" | "new"
/** What a side holds, without its bytes: `kind` is the content type its bytes sniff as. */
export type BinarySideInfo = { size: number; kind: string; hash?: string }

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
