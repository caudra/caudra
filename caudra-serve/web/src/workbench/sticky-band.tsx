import { useLayoutEffect, useMemo, useState, type ComponentProps, type ReactNode, type RefObject } from "react"
import { cn } from "cn"

import { FileTypeIcon } from "#web/components/file-icon"
import { LazyContextMenu } from "#web/components/ui/lazy-context-menu"
import { Chevron, Indent, ROW } from "./source-control/parts"
import { maxStickyRows, NOTHING_PINNED, pinnedOffset, revealOffset, samePlacement, stickyRows, treeSpans, type StickyPlacement } from "./sticky-rows"

/** What marks a pinned row, whose `data-sticky-path` names it. Pinned rows never carry the real
 * row's `data-path`, so a lookup by path finds only the row in the list. */
export const STICKY_ROW = "[data-sticky-row]"

type StickyOptions = {
  scroll: RefObject<HTMLElement | null>
  /** Each row's nesting level, a row's subtree being the deeper rows after it. */
  depths: readonly number[]
  rowHeight: number
  /** How far into the scrolled content the list starts. */
  margin?: number
  /** The height of a bar already pinned at the top of the scroller, which the band pins under. */
  inset?: number
}

export type StickyRows = {
  placement: StickyPlacement
  /** Scrolls row `index` into sight below the rows that pin above it, as little as it takes. */
  reveal: (index: number) => void
  /** Scrolls row `index` to where it pins in `slot`, so it takes the pinned row's place. */
  pin: (index: number, slot: number) => void
}

/** The rows of a virtualized tree of fixed-height rows that pin at the top of `scroll` while their
 * rows scroll under it. The scroller is followed on every scroll, as the virtualizer draws again
 * only when the rows it draws change, while a pinned row slides up pixel by pixel. */
export function useStickyRows({ scroll, depths, rowHeight, margin = 0, inset = 0 }: StickyOptions): StickyRows {
  const spans = useMemo(() => treeSpans(depths), [depths])
  const [placement, setPlacement] = useState(NOTHING_PINNED)
  useLayoutEffect(() => {
    const element = scroll.current
    if (!element) return
    const update = () => {
      const next = stickyRows(spans, element.scrollTop + inset - margin, rowHeight, maxStickyRows(element.clientHeight - inset, rowHeight))
      setPlacement(previous => samePlacement(previous, next) ? previous : next)
    }
    update()
    element.addEventListener("scroll", update, { passive: true })
    const observer = new ResizeObserver(update)
    observer.observe(element)
    return () => {
      element.removeEventListener("scroll", update)
      observer.disconnect()
    }
  }, [scroll, spans, rowHeight, margin, inset])
  const reveal = (index: number) => {
    const element = scroll.current
    if (!element) return
    const { scrollTop, clientHeight } = element
    const top = revealOffset(spans, index, { rowHeight, margin, inset, scrollTop, viewport: clientHeight, max: maxStickyRows(clientHeight - inset, rowHeight) })
    if (top !== null) element.scrollTo({ top })
  }
  const pin = (index: number, slot: number) => scroll.current?.scrollTo({ top: pinnedOffset(index, slot, rowHeight, margin, inset) })
  return { placement: { ...placement, indices: placement.indices.filter(index => index < depths.length) }, reveal, pin }
}

/** The pinned rows, drawn over the top of the list by `render`. Placed in the scroller just before
 * the list, it pins once the list reaches the top. Screen readers and the keyboard keep to the rows
 * in the list, so the band is hidden from them. */
export function StickyBand({ placement: { indices, shift }, rowHeight, inset = 0, children: render }: { placement: StickyPlacement; rowHeight: number; inset?: number; children: (index: number, slot: number) => ReactNode }) {
  if (indices.length === 0) return null
  const last = indices.length - 1
  return <div aria-hidden className="sticky z-20 h-0" style={{ top: inset }}>
    {indices.map((index, slot) => <div key={index} className="absolute left-0 w-full bg-background"
      style={{ top: slot * rowHeight + (slot === last ? shift : 0), height: rowHeight, zIndex: indices.length - slot }}>
      {render(index, slot)}
    </div>)}
    <div className="pointer-events-none absolute left-0 h-1.5 w-full bg-linear-to-b from-foreground/10 to-transparent" style={{ top: indices.length * rowHeight + shift }} />
  </div>
}

type PinnedFolderProps = {
  path: string
  label: ReactNode
  depth: number
  /** Where the row's indent starts, and the gap after it, as the row in the list draws them. */
  start: number
  indentGap?: number
  /** The gap between the chevron, the icon and the label. */
  gap?: number
  icon?: ReactNode
  /** What comes before the indent, such as a graph's lanes. */
  lead?: ReactNode
  trailing?: ReactNode
  /** The row's context menu, as the row in the list opens it. */
  menu?: ReactNode
  /** Scrolls the folder's row back to where it pins. */
  onReveal: () => void
  /** Folds the folder from its chevron. */
  onFold: () => void
} & Omit<ComponentProps<"div">, "onClick">

/** A pinned folder: its chevron folds it, a press anywhere else scrolls back to it. */
export function PinnedFolder({ path, label, depth, start, indentGap, gap = 4, icon, lead, trailing, menu, onReveal, onFold, className, ...props }: PinnedFolderProps) {
  const row = <div data-sticky-row data-sticky-path={path} title={path} className={cn(ROW, "h-full cursor-default text-[13px] select-none", className)} onClick={onReveal} {...props}>
    {lead}
    <Indent depth={depth} start={start} gap={indentGap} />
    <span className="flex h-full min-w-0 flex-1 items-center" style={{ gap }}>
      <button type="button" tabIndex={-1} aria-label={`Fold ${path}`} className="flex shrink-0" onClick={event => { event.stopPropagation(); onFold() }}><Chevron open /></button>
      {icon === undefined ? <FileTypeIcon path={path} folder open /> : icon}
      <span className="truncate">{label}</span>
      {trailing && <span className="ml-auto flex shrink-0 items-center gap-1">{trailing}</span>}
    </span>
  </div>
  return menu ? <LazyContextMenu content={menu}>{row}</LazyContextMenu> : row
}
