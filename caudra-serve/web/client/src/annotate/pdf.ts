import { spanned, type Mark, type Point, type Size } from "./marks"

/** The long side, in pixels, of a PDF page as the annotation editor draws on it. Marks are sized
 * against the page at this size wherever they show, so they look the same over the viewer's page,
 * in the editor and on the copy that goes to the chat. */
export const PAGE_EDGE = 1600
/** Notes keep positions on a page to a hundredth of a user unit. */
const PRECISION = 100
/** What the button that turns to a note's page says. */
export const SHOW_NOTE = "Show"
export const PDF_CHANGED = "The PDF changed after these notes were made. Check that they still line up."
export const UNREADABLE_PDF_NOTES = "Caudra cannot read the notes file beside this PDF, so it leaves it unchanged."

/** What pdf.js's `PageViewport` holds of a page drawn at some scale and turn: the page's view box,
 * its crop box clipped to its media box as [left, bottom, right, top] in user units with y growing
 * up, and the transform from user space to the drawing's pixels as [a, b, c, d, e, f]. */
export type PageView = Size & { viewBox: readonly number[]; transform: readonly number[] }

/** What page `page` of the PDF `name` is called in the chat and over the editor. */
export function pageName(name: string, page: number): string {
  return `${name}, page ${page}`
}

/** The scale that draws a page, `size` at scale 1, with its long side `PAGE_EDGE` pixels. */
export function editScale({ width, height }: Size): number {
  return PAGE_EDGE / Math.max(width, height)
}

/** `list`, in its page's own units, as drawn on `view`. A page's own units are user units from the
 * top left of its view box with its turn undone, which notes on a PDF record. */
export function shownMarks(view: PageView, list: Mark[]): Mark[] {
  const [left, , , top] = view.viewBox
  const [a, b, c, d, e, f] = view.transform
  return list.map((mark) =>
    carried(mark, ({ x, y }) => {
      const [userX, userY] = [left + x, top - y]
      return { x: a * userX + c * userY + e, y: b * userX + d * userY + f }
    })
  )
}

/** `list`, drawn on `view`, in its page's own units, kept on the page. */
export function pageMarks(view: PageView, list: Mark[]): Mark[] {
  const [left, bottom, right, top] = view.viewBox
  const [a, b, c, d, e, f] = view.transform
  const determinant = a * d - b * c
  const kept = (value: number, limit: number) => hundredths(Math.min(limit, Math.max(0, value)))
  return list.map((mark) => {
    const placed = carried(mark, ({ x, y }) => {
      const userX = (d * (x - e) - c * (y - f)) / determinant
      const userY = (a * (y - f) - b * (x - e)) / determinant
      return { x: kept(userX - left, right - left), y: kept(top - userY, top - bottom) }
    })
    return placed.kind === "rect" ? { ...placed, width: hundredths(placed.width), height: hundredths(placed.height) } : placed
  })
}

function hundredths(value: number): number {
  return Math.round(value * PRECISION) / PRECISION
}

/** `mark` with each of its points carried by `carry`. A box's corners are carried and the box spans
 * them again, since a turn changes which corner is its top left. */
function carried(mark: Mark, carry: (point: Point) => Point): Mark {
  switch (mark.kind) {
    case "arrow":
      return { ...mark, from: carry(mark.from), to: carry(mark.to) }
    case "rect":
      return { ...mark, ...spanned(carry({ x: mark.x, y: mark.y }), carry({ x: mark.x + mark.width, y: mark.y + mark.height })) }
    case "pen":
      return { ...mark, points: mark.points.map(carry) }
    case "text":
    case "marker":
      return { ...mark, at: carry(mark.at) }
  }
}
