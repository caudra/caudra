const ELLIPSIS = "…"
const UNPRINTABLE = /[\s\p{Cc}\p{Cf}]+/gu
const encoder = new TextEncoder()
const decoder = new TextDecoder()

export function clip(text: string, max: number) {
  return text.length > max
    ? text.slice(0, max - 1).replace(/[\uD800-\uDBFF]$/, "") + ELLIPSIS
    : text
}

export function oneLine(text: string, max: number) {
  return clip(text.replace(UNPRINTABLE, " ").trim(), max)
}

export function clipBytes(text: string, max: number) {
  const bytes = encoder.encode(text)
  if (bytes.length <= max) return text
  const kept = bytes.subarray(0, max - encoder.encode(ELLIPSIS).length)
  return decoder.decode(kept).replace(/\uFFFD$/, "") + ELLIPSIS
}
