export const DEFAULT_FONT_SIZE = 13
export const MIN_FONT_SIZE = 8
export const MAX_FONT_SIZE = 32

export function fontSizeWithin(size: number): number {
  return Math.min(MAX_FONT_SIZE, Math.max(MIN_FONT_SIZE, Math.round(size)))
}

/** The font size kept as `kept`, or the default for none or one out of range. */
export function keptFontSize(kept: string | null): number {
  const size = Number(kept)
  return kept !== null && Number.isInteger(size) && fontSizeWithin(size) === size ? size : DEFAULT_FONT_SIZE
}
