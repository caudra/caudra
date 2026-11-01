import { lazy, Suspense, useRef } from "react"
import { ChevronLeftIcon, ChevronRightIcon, PanelRightIcon, XIcon } from "lucide-react"

import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog"
import { usePanel } from "@/router"
import { mediaKey, type MediaItem } from "./model"
import ImageViewer from "./image-viewer"

const Preview = lazy(() => import("./preview"))

export default function Lightbox({
  item,
  items,
  select,
  close
}: {
  item: MediaItem
  items: MediaItem[]
  select: (item: MediaItem) => void
  close: () => void
}) {
  const trigger = useRef(document.activeElement)
  const { setPanel } = usePanel()
  const images = items.filter((entry) => entry.kind === "image")
  const position = images.findIndex((entry) => mediaKey(entry) === mediaKey(item))
  const browsable = position >= 0 && images.length > 1
  const move = (direction: number) => {
    if (browsable) select(images[(position + direction + images.length) % images.length])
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
        showCloseButton={false}
        aria-describedby={undefined}
        onCloseAutoFocus={(event) => {
          event.preventDefault()
          if (trigger.current instanceof HTMLElement) trigger.current.focus()
        }}
        onKeyDown={(event) => {
          if (item.kind !== "image") return
          if (event.key === "ArrowLeft" || event.key === "ArrowRight") {
            event.preventDefault()
            move(event.key === "ArrowLeft" ? -1 : 1)
          }
        }}
      >
        <div className="media-toolbar">
          <DialogTitle className="min-w-0 flex-1 truncate px-2">{item.title}</DialogTitle>
          {item.source?.type === "media" && (
            <button
              className="media-action"
              aria-label="Open in Preview"
              onClick={() => {
                if (item.source?.type === "media")
                  setPanel("preview", { media: item.source.sha256 })
                close()
              }}
            >
              <PanelRightIcon className="size-4" />
            </button>
          )}
          {item.kind === "image" && browsable && (
            <>
              <button className="media-action" aria-label="Previous image" onClick={() => move(-1)}>
                <ChevronLeftIcon className="size-4" />
              </button>
              <span className="text-xs tabular-nums">
                {position + 1} / {images.length}
              </span>
              <button className="media-action" aria-label="Next image" onClick={() => move(1)}>
                <ChevronRightIcon className="size-4" />
              </button>
            </>
          )}
          <button className="media-action" aria-label="Close media" onClick={close}>
            <XIcon className="size-5" />
          </button>
        </div>
        {item.kind === "image" && <ImageViewer item={item} move={move} />}
        {item.kind !== "image" && (
          <Suspense fallback={<p className="media-placeholder">Loading preview…</p>}>
            <Preview item={item} />
          </Suspense>
        )}
      </DialogContent>
    </Dialog>
  )
}
