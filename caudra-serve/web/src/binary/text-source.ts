import type { BinarySideName, BinarySource } from "./source"

const TEXT_TYPE = "text/plain; charset=utf-8"

/** The sides of a text diff as bytes, for a view that draws them: an empty or absent side is no file. */
export function textSource(path: string, old: string | null, next: string | null): BinarySource {
  const encoder = new TextEncoder()
  const bytes: Record<BinarySideName, Uint8Array<ArrayBuffer> | null> = { old: old ? encoder.encode(old) : null, new: next ? encoder.encode(next) : null }
  const present = (side: BinarySideName) => {
    const found = bytes[side]
    if (!found) throw new Error(`The ${side} side is absent.`)
    return found
  }
  return {
    path,
    side: side => bytes[side] && { size: bytes[side].length, kind: TEXT_TYPE },
    url: async side => URL.createObjectURL(new Blob([present(side)], { type: TEXT_TYPE })),
    read: async (side, offset, length) => present(side).slice(offset, offset + length),
  }
}
