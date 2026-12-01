/** VS Code's tree sticky scroll pins at most this many rows. */
const MAX_STICKY_ROWS = 7
/** The pinned rows never cover more than this share of the list's height. */
const MAX_BAND_SHARE = 0.4
/** A row must scroll this far above its slot to pin, so a row placed exactly at its slot does not
 * pin on a fractional scroll position. */
const SUBPIXEL = 1

/** Each row's parent, -1 at the top level, and the last row its subtree holds, itself when no row
 * is shown under it. */
export type TreeSpans = { parent: Int32Array; end: Int32Array }
/** The rows pinned at the top, outermost first, and how far the last one has slid up. */
export type StickyPlacement = { indices: number[]; shift: number }

export const NOTHING_PINNED: StickyPlacement = { indices: [], shift: 0 }

/** The parents and subtree ends of a tree listed as rows of nesting `depths`, where a row's
 * subtree is the rows after it that are deeper than it. */
export function treeSpans(depths: readonly number[]): TreeSpans {
  const parent = new Int32Array(depths.length).fill(-1)
  const end = new Int32Array(depths.length).fill(depths.length - 1)
  const open: number[] = []
  for (const [index, depth] of depths.entries()) {
    while (open.length > 0 && depths[open.at(-1)!]! >= depth) end[open.pop()!] = index - 1
    parent[index] = open.at(-1) ?? -1
    open.push(index)
  }
  return { parent, end }
}

/** The rows that pin while `offset` pixels of the list have scrolled under the top of the band,
 * following VS Code: slot `s` takes the `s`th ancestor of the row under it once that ancestor's own
 * row has scrolled above the slot, until its last row passes it. A subtree ending inside its slot
 * slides the last pinned row up. */
export function stickyRows({ parent, end }: TreeSpans, offset: number, rowHeight: number, max: number): StickyPlacement {
  const count = parent.length
  const indices: number[] = []
  for (let slot = 0; slot < max; slot++) {
    const slotTop = offset + slot * rowHeight
    if (slotTop < 0 || slotTop >= count * rowHeight) break
    const chain = ancestry(parent, Math.floor(slotTop / rowHeight))
    const candidate = chain[slot]
    if (candidate === undefined || (slot > 0 && chain[slot - 1] !== indices[slot - 1])) break
    if (candidate * rowHeight >= slotTop - SUBPIXEL || end[candidate] === candidate) break
    indices.push(candidate)
    const endBottom = (end[candidate]! + 1) * rowHeight
    if (slotTop + rowHeight > endBottom) return { indices, shift: endBottom - slotTop - rowHeight }
  }
  return indices.length === 0 ? NOTHING_PINNED : { indices, shift: 0 }
}

/** How many rows may pin in a list `viewport` pixels tall. */
export function maxStickyRows(viewport: number, rowHeight: number): number {
  return Math.max(0, Math.min(MAX_STICKY_ROWS, Math.floor(viewport * MAX_BAND_SHARE / rowHeight)))
}

/** Where a list scrolls to show row `index` whole, below the ancestors that pin above it, or null
 * when it is already in sight. The list starts `margin` pixels into the scrolled content, and
 * `inset` pixels at the top of the view are taken by a bar the band pins under. */
export function revealOffset(spans: TreeSpans, index: number, geometry: { rowHeight: number; margin: number; inset: number; scrollTop: number; viewport: number; max: number }): number | null {
  const { rowHeight, margin, inset, scrollTop, viewport, max } = geometry
  const top = margin + index * rowHeight
  const pinned = Math.min(ancestry(spans.parent, index).length - 1, max) * rowHeight
  if (top < scrollTop + inset + pinned) return top - inset - pinned
  if (top + rowHeight > scrollTop + viewport) return top + rowHeight - viewport
  return null
}

/** Where a list scrolls to put row `index` exactly where it pins in `slot`. */
export function pinnedOffset(index: number, slot: number, rowHeight: number, margin: number, inset: number): number {
  return margin + (index - slot) * rowHeight - inset
}

export function samePlacement(a: StickyPlacement, b: StickyPlacement): boolean {
  return a.shift === b.shift && a.indices.length === b.indices.length && a.indices.every((index, slot) => index === b.indices[slot])
}

/** Row `index` and the rows above it in the tree, outermost first. */
function ancestry(parent: Int32Array, index: number): number[] {
  const chain: number[] = []
  for (let at = index; at >= 0; at = parent[at]!) chain.push(at)
  return chain.reverse()
}
