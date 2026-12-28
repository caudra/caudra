import { ChevronLeftIcon, ChevronRightIcon } from "lucide-react"

import type { ImageMedia } from "@/media/model"

/** Media that open one after another in the same dialog. */
export interface Browse {
  /** What each is called. */
  noun: "image" | "artifact"
  /** The place of the one shown. */
  index: number
  count: number
  /** Shows the one at `index`, counted around from either end. */
  go: (index: number) => void
  /** The images right beside an image shown, which a finger turns to. */
  previous?: ImageMedia
  next?: ImageMedia
}

/** Buttons that turn `browse` one back and one on, around the place it is at. */
export function Stepper({ browse: { noun, index, count, go } }: { browse: Browse }) {
  return (
    <div className="flex shrink-0 items-center">
      <button className="media-action" aria-label={`Previous ${noun}`} title={`Previous ${noun}`} onClick={() => go(index - 1)}>
        <ChevronLeftIcon className="size-4" />
      </button>
      <span className="text-xs whitespace-nowrap tabular-nums" data-testid="media-position">
        {index + 1} / {count}
      </span>
      <button className="media-action" aria-label={`Next ${noun}`} title={`Next ${noun}`} onClick={() => go(index + 1)}>
        <ChevronRightIcon className="size-4" />
      </button>
    </div>
  )
}
