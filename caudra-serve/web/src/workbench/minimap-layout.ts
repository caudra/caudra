/** The CSS pixels one document line takes in the minimap. */
export const ROW_HEIGHT = 2
/** The CSS pixels one character column takes in the minimap. */
export const CHAR_WIDTH = 1
export const MINIMAP_WIDTH = 80
export const MAX_COLUMNS = MINIMAP_WIDTH / CHAR_WIDTH
export const MIN_SLIDER_HEIGHT = 8
/** Editors narrower than this hide the minimap. */
export const MIN_EDITOR_WIDTH = 480

export type Viewport = {
  lineCount: number
  /** The 0-based, fractional document line at the top of the editor. */
  firstLine: number
  /** The 0-based, fractional document line at the bottom of the editor. */
  lastLine: number
  scrollTop: number
  scrollHeight: number
  clientHeight: number
  mapHeight: number
}

export type Layout = {
  /** How far the minimap's rows are scrolled, in CSS pixels. */
  mapOffset: number
  sliderTop: number
  sliderHeight: number
  /** The first row the minimap shows, 0-based. */
  firstRow: number
  /** The row after the last one the minimap shows. */
  lastRow: number
  /** Slider pixels per editor scroll pixel, 0 when dragging cannot scroll. */
  ratio: number
  maxScroll: number
}

const clamp = (value: number, low: number, high: number) => Math.min(Math.max(value, low), high)

/** Where the minimap's rows and slider sit for the editor's scroll position. Rows taller than
 * the minimap scroll with the editor, so its top and bottom meet the file's. */
export function layout(viewport: Viewport): Layout {
  const { lineCount, firstLine, lastLine, scrollTop, scrollHeight, clientHeight, mapHeight } = viewport
  const contentHeight = lineCount * ROW_HEIGHT
  const maxScroll = Math.max(0, scrollHeight - clientHeight)
  const progress = maxScroll > 0 ? clamp(scrollTop / maxScroll, 0, 1) : 0
  const mapOffset = Math.max(0, contentHeight - mapHeight) * progress
  const sliderHeight = Math.max(MIN_SLIDER_HEIGHT, (lastLine - firstLine) * ROW_HEIGHT)
  const track = Math.max(0, Math.min(contentHeight, mapHeight) - sliderHeight)
  return {
    mapOffset,
    sliderTop: clamp(firstLine * ROW_HEIGHT - mapOffset, 0, track),
    sliderHeight,
    firstRow: Math.floor(mapOffset / ROW_HEIGHT),
    lastRow: Math.min(lineCount, Math.ceil((mapOffset + mapHeight) / ROW_HEIGHT)),
    ratio: maxScroll > 0 ? track / maxScroll : 0,
    maxScroll,
  }
}

/** The viewport of a scroller whose content the minimap draws as rows `lineHeight` pixels tall. */
export function pixelViewport({ scrollTop, scrollHeight, clientHeight }: Pick<Viewport, "scrollTop" | "scrollHeight" | "clientHeight">, lineHeight: number): Omit<Viewport, "mapHeight"> {
  return {
    lineCount: Math.ceil(scrollHeight / lineHeight),
    firstLine: scrollTop / lineHeight,
    lastLine: (scrollTop + clientHeight) / lineHeight,
    scrollTop, scrollHeight, clientHeight,
  }
}

/** The 1-based document line drawn at `y` pixels from the minimap's top. */
export function lineAt(y: number, { mapOffset }: Layout, lineCount: number): number {
  return clamp(Math.floor((y + mapOffset) / ROW_HEIGHT), 0, lineCount - 1) + 1
}

/** The editor's scroll position after the slider moved `delta` pixels from where a drag began. */
export function dragScrollTop(start: number, delta: number, { ratio, maxScroll }: Pick<Layout, "ratio" | "maxScroll">): number {
  return ratio > 0 ? clamp(start + delta / ratio, 0, maxScroll) : start
}
