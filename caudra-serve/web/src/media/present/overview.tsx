import { useEffect, useState, type RefObject } from "react"

import { NearRoot } from "#web/chat/near"
import type { Fields } from "@/drawing/restore"
import type { Slide } from "@/drawing/slides"
import type { PictureOptions } from "../drawing-render"
import { OVERVIEW, slideTitle } from "../drawing-words"
import { useFocusInside } from "./focus"
import { NearSlide, SlideImage, type Turn } from "./picture"

/** The columns of the overview's grid as the page lays it out, 1 where it lays out none. */
export function overviewColumns(grid: HTMLElement | null): number {
  const columns = grid ? getComputedStyle(grid).gridTemplateColumns.split(" ").filter(Boolean).length : 0
  return Math.max(1, columns)
}

/** Every slide of the deck as a grid of pictures, each with its number and title, `selected` marked,
 * which keys move and Enter opens, holding the focus while open, and a click opens the slide clicked. Pictures draw as they come
 * near the grid's visible part, one at a time through `turn`. */
export function Overview({
  hash,
  file,
  slides,
  options,
  selected,
  turn,
  grid,
  open,
}: {
  hash: string
  file: Fields
  slides: readonly Slide[]
  options: PictureOptions
  selected: number
  turn: Turn
  grid: RefObject<HTMLElement | null>
  open: (index: number) => void
}) {
  const [view, setView] = useState<HTMLElement | null>(null)
  useFocusInside(view)
  useEffect(() => {
    grid.current = view
  }, [view])
  useEffect(() => {
    view?.children[selected]?.scrollIntoView?.({ block: "nearest" })
  }, [view, selected])
  return (
    <nav
      ref={setView}
      tabIndex={-1}
      aria-label={OVERVIEW}
      className="absolute inset-0 z-10 grid auto-rows-min grid-cols-[repeat(auto-fill,minmax(12rem,1fr))] gap-3 overflow-y-auto bg-black p-4 outline-none"
      data-testid="slide-overview"
    >
      <NearRoot.Provider value={view}>
        {slides.map((slide, index) => {
          const title = `${index + 1} ${slideTitle(slide.name, index)}`
          return (
            <NearSlide key={slide.id} current={index === selected} className="flex aspect-video min-w-0 flex-col items-center gap-1 rounded border-2 border-white/20 p-1 text-sm aria-[current=true]:border-white" go={() => open(index)}>
              {(near) => (
                <>
                  <span className="flex min-h-0 w-full flex-1 items-center justify-center">
                    <SlideImage hash={hash} file={file} slide={slide} options={options} alt="" className="max-h-full max-w-full object-contain" deferred={!near} turn={turn} />
                  </span>
                  <span className="w-full truncate text-center">{title}</span>
                </>
              )}
            </NearSlide>
          )
        })}
      </NearRoot.Provider>
    </nav>
  )
}
