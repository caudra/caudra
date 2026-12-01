/** The part of one text item a match covers, from `start` up to `end`. */
export type Piece = { item: number; start: number; end: number }

const SEPARATOR = " "
const HIGHLIGHT = "highlight"
/** pdf.js's class for a highlight inside a text layer span, which keeps it in the span's flow. */
const APPENDED = "appended"
const SELECTED = "selected"

/** Every match of `term` in a page whose text items are `items`, read as one text with a space
 * between items, each as the pieces of the items it covers. Case does not count. */
export function findMatches(items: readonly string[], term: string): Piece[][] {
  const wanted = term.toLocaleLowerCase()
  if (!wanted) return []
  const lowered = items.map((item) => item.toLocaleLowerCase())
  const starts: number[] = []
  let text = ""
  for (const item of lowered) {
    if (item && text) text += SEPARATOR
    starts.push(text.length)
    text += item
  }
  const matches: Piece[][] = []
  for (let at = text.indexOf(wanted); at >= 0; at = text.indexOf(wanted, at + wanted.length)) {
    const end = at + wanted.length
    const pieces: Piece[] = []
    lowered.forEach((item, index) => {
      const from = Math.max(at, starts[index]!)
      const to = Math.min(end, starts[index]! + item.length)
      if (from < to) pieces.push({ item: index, start: from - starts[index]!, end: to - starts[index]! })
    })
    matches.push(pieces)
  }
  return matches
}

function piece(text: string, className?: string): Node {
  if (!className) return document.createTextNode(text)
  const span = document.createElement("span")
  span.className = className
  span.textContent = text
  return span
}

/** Marks every match of `term` in the text layer spans `spans`, which show `items`, and the
 * `selected` match apart. Answers the first span of the selected match. */
export function highlight(spans: readonly HTMLElement[], items: readonly string[], term: string, selected?: number): HTMLElement | null {
  spans.forEach((span, index) => {
    if (span.querySelector(`.${HIGHLIGHT}`)) span.textContent = items[index] ?? ""
  })
  const marked = new Map<number, { piece: Piece; className: string }[]>()
  findMatches(items, term).forEach((pieces, match) => {
    pieces.forEach((covered, index) => {
      const place = pieces.length === 1 ? "" : index === 0 ? " begin" : index === pieces.length - 1 ? " end" : " middle"
      const className = `${HIGHLIGHT} ${APPENDED}${place}${match === selected ? ` ${SELECTED}` : ""}`
      marked.set(covered.item, [...(marked.get(covered.item) ?? []), { piece: covered, className }])
    })
  })
  for (const [index, pieces] of marked) {
    const span = spans[index]
    const text = items[index]
    if (!span || text === undefined) continue
    const parts: Node[] = []
    let at = 0
    for (const { piece: covered, className } of pieces) {
      if (covered.start > at) parts.push(piece(text.slice(at, covered.start)))
      parts.push(piece(text.slice(covered.start, covered.end), className))
      at = covered.end
    }
    if (at < text.length) parts.push(piece(text.slice(at)))
    span.replaceChildren(...parts)
  }
  return spans.map((span) => span.querySelector<HTMLElement>(`.${SELECTED}`)).find(Boolean) ?? null
}
