import "#web/chat/sticky.css"

/** The class of a row whose header stays in sight while the row does. */
export const STICKY_SCOPE = "sticky-scope"
/** The class of that header, a child of its scope. */
export const STICKY_HEADER = "sticky-header"
/** Where a scope keeps its header's height, which the headers of the rows it
 * holds pin below. */
export const HEADER_HEIGHT = "--sticky-height"

const headers =
  typeof ResizeObserver === "undefined"
    ? null
    : new ResizeObserver((entries) => {
        for (const { target, borderBoxSize } of entries) {
          const height = borderBoxSize[0]?.blockSize
          if (height !== undefined && target.parentElement) target.parentElement.style.setProperty(HEADER_HEIGHT, `${height}px`)
        }
      })

/** The ref of a sticky header whose rows hold rows with headers of their own,
 * which tells its scope how tall it is. One observer serves every header. */
export function measureHeader(header: HTMLElement | null) {
  if (header === null || headers === null) return
  headers.observe(header)
  return () => headers.unobserve(header)
}

/** Once the reader folds a row from its header, brings the row back into
 * sight if the fold left it above the view, as folding from a pinned header
 * does. A row already in sight does not move. */
export function keepFoldInSight(header: Element) {
  const scope = header.closest(`.${STICKY_SCOPE}`)
  if (scope !== null) requestAnimationFrame(() => scope.scrollIntoView({ block: "nearest" }))
}
