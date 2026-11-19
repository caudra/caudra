import { useCallback, useEffect, useRef, useState, type PointerEvent, type RefObject } from "react"

import type { Draft } from "@/composer/draft"
import { chipRanges, editChipLabel, type ChipRange } from "@/composer/pastes"
import { Tooltip, TooltipContent, TooltipTrigger } from "#web/components/ui/tooltip"

const PREVIEW_LINES = 6
const PREVIEW_CHARACTERS = 400
const CHIP_MARKS = 'mark[data-kind="paste"]'
const ELLIPSIS = "…"
const SECONDARY_BUTTON = 2
const FALLBACK_LINE_PX = 16

interface Hit {
  chip: ChipRange
  left: number
  top: number
  width: number
  height: number
}

/** The start of `text` a chip's tooltip shows: its first lines, cut short when long. */
export function pastePreview(text: string): string {
  const lines = text.split("\n")
  const characters = [...lines.slice(0, PREVIEW_LINES).join("\n")]
  const shown = characters.slice(0, PREVIEW_CHARACTERS).join("")
  return lines.length > PREVIEW_LINES || characters.length > PREVIEW_CHARACTERS ? `${shown}${ELLIPSIS}` : shown
}

function sameHits(shown: Hit[], measured: Hit[]): boolean {
  return (
    shown.length === measured.length &&
    shown.every(
      (hit, index) =>
        hit.chip.id === measured[index].chip.id &&
        hit.chip.start === measured[index].chip.start &&
        hit.left === measured[index].left &&
        hit.top === measured[index].top &&
        hit.width === measured[index].width &&
        hit.height === measured[index].height
    )
  )
}

function measureHits(shown: HTMLDivElement): Hit[] {
  const base = shown.getBoundingClientRect()
  return [...shown.querySelectorAll<HTMLElement>(CHIP_MARKS)].flatMap((mark) => {
    const chip = { id: Number(mark.dataset.pasteId), start: Number(mark.dataset.start), end: Number(mark.dataset.end) }
    return [...mark.getClientRects()].map((rect) => ({
      chip,
      left: rect.left - base.left + shown.scrollLeft,
      top: rect.top - base.top + shown.scrollTop,
      width: rect.width,
      height: rect.height
    }))
  })
}

/** Scrolls `field` by a wheel turned over a chip, which sits outside the
 * field, and keeps the page still only when the field took the scroll. */
function forwardWheel(field: HTMLTextAreaElement, event: WheelEvent) {
  const unit =
    event.deltaMode === WheelEvent.DOM_DELTA_LINE
      ? Number.parseFloat(getComputedStyle(field).lineHeight) || FALLBACK_LINE_PX
      : event.deltaMode === WheelEvent.DOM_DELTA_PAGE
        ? field.clientHeight
        : 1
  const { scrollLeft, scrollTop } = field
  field.scrollBy(event.deltaX * unit, event.deltaY * unit)
  if (field.scrollLeft !== scrollLeft || field.scrollTop !== scrollTop) event.preventDefault()
}

/** Lets a right press on a chip reach the field under it, so the field's own
 * context menu opens there, until that menu or the next press comes. */
function passSecondaryPress(event: PointerEvent<HTMLButtonElement>) {
  if (event.button !== SECONDARY_BUTTON) return
  const button = event.currentTarget
  const done = new AbortController()
  const restore = () => {
    button.style.pointerEvents = ""
    done.abort()
  }
  button.style.pointerEvents = "none"
  window.addEventListener("contextmenu", restore, { capture: true, signal: done.signal })
  window.addEventListener("pointerdown", restore, { capture: true, signal: done.signal })
}

/** Buttons over each chip `backdrop` marks, one per line box of its label, so
 * a click or tap on a chip opens that occurrence with `open`. The layer takes
 * no pointer events itself, so the text around chips selects as it always
 * does. A button takes the press, and keeps the field's focus and selection
 * by refusing it on mousedown, while a wheel over it scrolls the field and a
 * right press falls through to the field's menu. A drag from the text that
 * ends on a chip clicks nothing, since a click goes to where the press and
 * the release share an ancestor. Boxes are measured again when a chip moves
 * in the text, the field resizes, or fonts finish loading. */
export function PasteChips({
  backdrop,
  field,
  draft,
  open
}: {
  backdrop: RefObject<HTMLDivElement | null>
  field: RefObject<HTMLTextAreaElement | null>
  draft: Draft
  open: (chip: ChipRange) => void
}) {
  const shifted = useRef<HTMLDivElement>(null)
  const measure = useRef<() => void>(() => undefined)
  const [hits, setHits] = useState<Hit[]>([])
  const chips = chipRanges(draft)
  const layout = chips.map(({ id, start, end }) => `${id}:${start}:${end}`).join(" ")
  const showing = chips.length > 0

  useEffect(() => {
    const textarea = field.current
    const shown = backdrop.current
    if (!textarea || !shown || !showing) {
      setHits((current) => (current.length ? [] : current))
      return
    }
    let frame = 0
    const follow = () => {
      if (shifted.current) shifted.current.style.transform = `translate(${-textarea.scrollLeft}px, ${-textarea.scrollTop}px)`
    }
    measure.current = () => {
      cancelAnimationFrame(frame)
      frame = requestAnimationFrame(() => {
        const measured = measureHits(shown)
        setHits((current) => (sameHits(current, measured) ? current : measured))
        follow()
      })
    }
    textarea.addEventListener("scroll", follow, { passive: true })
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(() => measure.current())
    observer?.observe(textarea)
    void document.fonts?.ready.then(() => measure.current())
    return () => {
      cancelAnimationFrame(frame)
      measure.current = () => undefined
      textarea.removeEventListener("scroll", follow)
      observer?.disconnect()
    }
  }, [backdrop, field, showing])

  useEffect(() => measure.current(), [layout])

  const layer = useCallback(
    (node: HTMLDivElement | null) => {
      if (!node) return
      const wheeled = (event: WheelEvent) => {
        if (field.current) forwardWheel(field.current, event)
      }
      node.addEventListener("wheel", wheeled, { passive: false })
      return () => node.removeEventListener("wheel", wheeled)
    },
    [field]
  )

  if (hits.length === 0) return null
  const texts = new Map(draft.pastes?.map((paste) => [paste.id, paste.text]))
  return (
    <div ref={layer} className="composer-chips">
      <div ref={shifted}>
        {hits.map(({ chip, ...box }, index) => {
          const text = texts.get(chip.id)
          if (text === undefined) return null
          const first = hits.findIndex((hit) => hit.chip.start === chip.start) === index
          const button = (
            <button
              key={index}
              type="button"
              tabIndex={-1}
              className="composer-chip"
              style={box}
              aria-label={editChipLabel(text)}
              aria-hidden={first ? undefined : true}
              data-paste-chip={chip.id}
              onPointerDown={passSecondaryPress}
              onMouseDown={(event) => event.preventDefault()}
              onClick={() => open(chip)}
            />
          )
          return first ? (
            <Tooltip key={index}>
              <TooltipTrigger asChild>{button}</TooltipTrigger>
              <TooltipContent side="top" className="max-w-md">
                <pre className="font-mono text-xs whitespace-pre-wrap break-all" data-testid="paste-preview">
                  {pastePreview(text)}
                </pre>
              </TooltipContent>
            </Tooltip>
          ) : (
            button
          )
        })}
      </div>
    </div>
  )
}
