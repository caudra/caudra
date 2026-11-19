import { useEffect, useRef, useState, type RefObject } from "react"

import type { Draft } from "@/composer/draft"
import { pasteLines } from "@/composer/pastes"
import { Tooltip, TooltipContent, TooltipTrigger } from "#web/components/ui/tooltip"
import { counted } from "#web/lib/clipboard"

const PREVIEW_LINES = 6
const PREVIEW_CHARACTERS = 400
const CHIP_MARKS = 'mark[data-kind="paste"]'
const ELLIPSIS = "…"

interface Hit {
  id: number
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

export function editChipLabel(text: string): string {
  return `Edit pasted text, ${counted(pasteLines(text), "line", "lines")}`
}

/** Buttons over each chip `backdrop` marks, one per line box of its label, so
 * a click or tap on a chip opens it with `open`. The layer takes no pointer
 * events itself, so the text around chips selects as it always does. A
 * button takes the press, and keeps the field's focus and selection by
 * refusing it on mousedown. A drag from the text that ends on a chip clicks
 * nothing, since a click goes to where the press and the release share an
 * ancestor. */
export function PasteChips({
  backdrop,
  field,
  draft,
  open
}: {
  backdrop: RefObject<HTMLDivElement | null>
  field: RefObject<HTMLTextAreaElement | null>
  draft: Draft
  open: (id: number) => void
}) {
  const shifted = useRef<HTMLDivElement>(null)
  const [hits, setHits] = useState<Hit[]>([])
  const layout = draft.pastes?.length ? draft.text : ""

  useEffect(() => {
    const textarea = field.current
    const shown = backdrop.current
    if (!textarea || !shown || layout === "") {
      setHits((current) => (current.length ? [] : current))
      return
    }
    let frame = 0
    const follow = () => {
      if (shifted.current) shifted.current.style.transform = `translate(${-textarea.scrollLeft}px, ${-textarea.scrollTop}px)`
    }
    const measure = () => {
      cancelAnimationFrame(frame)
      frame = requestAnimationFrame(() => {
        const base = shown.getBoundingClientRect()
        setHits(
          [...shown.querySelectorAll<HTMLElement>(CHIP_MARKS)].flatMap((mark) =>
            [...mark.getClientRects()].map((rect) => ({
              id: Number(mark.dataset.pasteId),
              left: rect.left - base.left + shown.scrollLeft,
              top: rect.top - base.top + shown.scrollTop,
              width: rect.width,
              height: rect.height
            }))
          )
        )
        follow()
      })
    }
    measure()
    textarea.addEventListener("scroll", follow, { passive: true })
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(measure)
    observer?.observe(textarea)
    return () => {
      cancelAnimationFrame(frame)
      textarea.removeEventListener("scroll", follow)
      observer?.disconnect()
    }
  }, [backdrop, field, layout])

  if (hits.length === 0) return null
  const texts = new Map(draft.pastes?.map((paste) => [paste.id, paste.text]))
  return (
    <div className="composer-chips">
      <div ref={shifted}>
        {hits.map(({ id, ...box }, index) => {
          const text = texts.get(id)
          if (text === undefined) return null
          const first = hits.findIndex((hit) => hit.id === id) === index
          const button = (
            <button
              key={index}
              type="button"
              tabIndex={-1}
              className="composer-chip"
              style={box}
              aria-label={editChipLabel(text)}
              aria-hidden={first ? undefined : true}
              data-paste-chip={id}
              onMouseDown={(event) => event.preventDefault()}
              onClick={() => open(id)}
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
