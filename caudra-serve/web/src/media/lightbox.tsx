import { lazy, Suspense, useEffect, useRef, useState, type KeyboardEvent, type ReactNode } from "react"
import { XIcon } from "lucide-react"

import { Dialog, DialogContent, DialogTitle } from "#web/components/ui/dialog"
import type { MediaItem } from "@/media/model"
import type { LiveSheet } from "@/media/sheet"
import { imageCache } from "./image-cache"
import ImageViewer from "./image-viewer"
import { Stepper, type Browse } from "./stepper"

const Preview = lazy(() => import("./preview"))
/** A find bar in the preview, which closes on Escape before the dialog does. */
const FIND_BAR = '[role="search"]'
/** What moves with the arrow keys itself. */
const OWN_ARROWS =
  'input, textarea, select, audio, video, [contenteditable]:not([contenteditable="false"]), [role="grid"], [role="slider"], [role="menu"], [role="listbox"], [role="radiogroup"], [role="tablist"], [data-testid="sheet-viewer"]'

/** Where a key moves in `browse`, or null for a key that moves nowhere. */
function keyTarget(key: string, { index, count }: Browse): number | null {
  switch (key) {
    case "ArrowLeft":
      return index - 1
    case "ArrowRight":
      return index + 1
    case "Home":
      return 0
    case "End":
      return count - 1
    default:
      return null
  }
}

/** One media item over the page. `browse` turns it to others, and `viewKey` names the view, which
 * starts anew when it changes. `filled` covers the whole page, and `actions` join the toolbar. */
export default function Lightbox({
  item,
  viewKey,
  live,
  browse,
  filled = false,
  heading,
  actions,
  close
}: {
  item: MediaItem
  viewKey: string
  live?: LiveSheet | null
  browse?: Browse
  filled?: boolean
  /** Shows under the title. */
  heading?: ReactNode
  actions?: ReactNode
  close: () => void
}) {
  const trigger = useRef(document.activeElement)
  const [decoded] = useState(imageCache)
  useEffect(() => decoded.forget, [decoded])
  const moves = browse && browse.count > 1 ? browse : null
  const move = (direction: number) => moves?.go(moves.index + direction)
  const turn = (event: KeyboardEvent<HTMLElement>) => {
    if (!moves || event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return
    const { target, currentTarget } = event
    if (!(target instanceof Element) || !currentTarget.contains(target) || target.closest(OWN_ARROWS)) return
    const next = keyTarget(event.key, moves)
    if (next === null) return
    event.preventDefault()
    moves.go(next)
  }
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) close()
      }}
    >
      <DialogContent
        className="media-dialog"
        data-filled={filled || undefined}
        showCloseButton={false}
        foldable={false}
        aria-describedby={undefined}
        onEscapeKeyDown={(event) => {
          if (event.target instanceof Element && event.target.closest(FIND_BAR)) event.preventDefault()
        }}
        onCloseAutoFocus={(event) => {
          event.preventDefault()
          if (trigger.current instanceof HTMLElement) trigger.current.focus()
        }}
        onKeyDown={turn}
      >
        <div className="media-toolbar @container/artifact flex-nowrap!">
          <div className="min-w-0 flex-1 px-2">
            <DialogTitle className="truncate">{item.title}</DialogTitle>
            {heading}
          </div>
          {moves && <Stepper browse={moves} />}
          {actions}
          <button className="media-action" aria-label="Close media" onClick={close}>
            <XIcon className="size-5" />
          </button>
        </div>
        {item.kind === "image" ? (
          <ImageViewer key={viewKey} item={item} neighbours={moves ?? undefined} move={move} images={decoded} />
        ) : (
          <Suspense fallback={<p className="media-placeholder">Loading preview…</p>}>
            <Preview key={viewKey} item={item} live={live} />
          </Suspense>
        )}
      </DialogContent>
    </Dialog>
  )
}
