import { ChevronDownIcon, TextQuoteIcon, type LucideIcon } from "lucide-react"
import { useEffect, useRef, useState, type ReactNode } from "react"
import { createPortal } from "react-dom"
import { toast } from "sonner"

import { keyLabel, MAC } from "#web/annotate/keys"
import {
  CITE_KEYS,
  NOTHING_TO_CITE,
  citedRange,
  selectedContext,
  type Cited
} from "#web/chat/cite-source"
import { CITE_LABEL, CITED_OUT_OF_VIEW, QUOTE_ELSEWHERE } from "@/chat/cite-words"
import type { Context } from "@/composer/draft"
import type { Source } from "@/sessions/source"
import { Button } from "#web/components/ui/button"
import { COARSE_POINTER } from "#web/lib/soft-keyboard"
import { pickSessionFor } from "#web/sessions/send-to-session"
import { useApp } from "@/store"

const CITE_OFFER = "[data-cite-offer]"
const COMPOSER = ".composer"
const OFFER_GAP_PX = 8
const OFFER_WIDTH_PX = 296
const OFFER_HEIGHT_PX = 44

interface Offer {
  context: Context
  top: number
  left: number
}

function offerAt(accepts: (cited: Cited) => boolean): Offer | null {
  const cited = citedRange()
  if (!cited || !accepts(cited)) return null
  const rects = cited.range.getClientRects()
  const first = rects[0] ?? cited.range.getBoundingClientRect()
  const last = rects[rects.length - 1] ?? first
  const above = first.top - OFFER_GAP_PX - OFFER_HEIGHT_PX
  const below = last.bottom + OFFER_GAP_PX
  const belowFits = below + OFFER_HEIGHT_PX + OFFER_GAP_PX <= window.innerHeight
  const touch = window.matchMedia(COARSE_POINTER).matches
  const anchor = touch ? last : first
  return {
    context: cited.context,
    top: touch
      ? belowFits
        ? below
        : Math.max(OFFER_GAP_PX, above)
      : above >= OFFER_GAP_PX
        ? above
        : below,
    left: Math.max(
      OFFER_GAP_PX,
      Math.min(anchor.left, window.innerWidth - OFFER_WIDTH_PX - OFFER_GAP_PX)
    )
  }
}

export function cite(
  addContext: (sessionId: string, context: Context) => boolean,
  sessionId: string,
  context = selectedContext()
): boolean {
  if (!context) {
    toast.error(NOTHING_TO_CITE)
    return false
  }
  if (!addContext(sessionId, context)) return false
  document.getSelection()?.removeAllRanges()
  if (!document.querySelector(COMPOSER)?.getClientRects().length) toast.success(CITED_OUT_OF_VIEW)
  return true
}

interface SelectionOfferProps {
  /** Whether this offer takes what the selection cites. */
  accepts: (cited: Cited) => boolean
  /** What the offer's buttons do together, as a screen reader names them. */
  label: string
  /** What the offer shows for the cited `context`. `done` takes the offer away. */
  children: (context: Context, done: () => void) => ReactNode
}

/** Buttons over the page's selection, while it cites something `accepts` takes. */
export function SelectionOffer({ accepts, label, children }: SelectionOfferProps) {
  const [offer, setOffer] = useState<Offer | null>(null)
  const accepting = useRef(accepts)
  accepting.current = accepts
  useEffect(() => {
    let pressed = false
    let offered = false
    let frame = 0
    const show = () => {
      const next = pressed ? null : offerAt(accepting.current)
      offered = next !== null
      setOffer(next)
    }
    const update = () => {
      cancelAnimationFrame(frame)
      frame = requestAnimationFrame(show)
    }
    const follow = () => {
      if (offered) update()
    }
    const press = (event: PointerEvent) => {
      if (event.target instanceof Element && event.target.closest(CITE_OFFER)) return
      pressed = true
      update()
    }
    const release = () => {
      pressed = false
      update()
    }
    document.addEventListener("selectionchange", update)
    document.addEventListener("pointerdown", press)
    document.addEventListener("pointerup", release)
    document.addEventListener("pointercancel", release)
    window.addEventListener("scroll", follow, { capture: true, passive: true })
    window.addEventListener("resize", follow)
    return () => {
      cancelAnimationFrame(frame)
      document.removeEventListener("selectionchange", update)
      document.removeEventListener("pointerdown", press)
      document.removeEventListener("pointerup", release)
      document.removeEventListener("pointercancel", release)
      window.removeEventListener("scroll", follow, { capture: true })
      window.removeEventListener("resize", follow)
    }
  }, [])
  if (!offer) return null
  return createPortal(
    <div
      role="group"
      aria-label={label}
      data-cite-offer
      className="fixed z-50 flex rounded-md shadow-md animate-in fade-in zoom-in-95 duration-150"
      style={{ top: offer.top, left: offer.left }}
      onPointerDown={(event) => event.preventDefault()}
    >
      {children(offer.context, () => setOffer(null))}
    </div>,
    document.body
  )
}

/** An offer's button, `label`, that adds the selection, and beside it, with `more`, a chevron that
 * picks where. */
export function OfferButtons({ label, icon: Icon, add, more }: { label: string; icon: LucideIcon; add: () => void; more?: { label: string; pick: () => void } }) {
  return (
    <>
      <Button type="button" size="sm" variant="secondary" className={more ? "h-9 max-w-64 rounded-r-none border border-r-0" : "h-9 max-w-64 border"} title={`${label} (${keyLabel(CITE_KEYS, MAC)})`} onClick={add}>
        <Icon />
        <span className="truncate">{label}</span>
      </Button>
      {more && (
        <Button type="button" size="icon-lg" variant="secondary" className="rounded-l-none border" aria-label={more.label} title={more.label} aria-haspopup="dialog" onClick={more.pick}>
          <ChevronDownIcon />
        </Button>
      )}
    </>
  )
}

/** Where quotes from `sessionId` go when they go to another session, remembered apart from other
 * sources. */
export function quoteSource(sessionId: string): Source {
  return { kind: "other", key: `quote:${sessionId}` }
}

/** Opens the picker to quote `context` from `sessionId` in another session, which it leaves out. */
export function quoteElsewhere(sessionId: string, context: Context) {
  pickSessionFor(quoteSource(sessionId), () => ({ context }), { except: sessionId })
}

/** The chat's offer to cite a selection in `sessionId`'s composer, or in another session's, for
 * the sources beside it that name no destination of their own, so a chat kept open behind
 * another offers nothing. */
export function CiteSelection({ sessionId }: { sessionId: string }) {
  const addContext = useApp((state) => state.addContext)
  const anchor = useRef<HTMLSpanElement>(null)
  const beside = (cited: Cited) => cited.destination === null && (anchor.current?.parentElement?.contains(cited.range.commonAncestorContainer) ?? false)
  return (
    <>
      <span ref={anchor} hidden />
      <SelectionOffer accepts={beside} label={CITE_LABEL}>
        {(context, done) => (
          <OfferButtons
            label={CITE_LABEL}
            icon={TextQuoteIcon}
            add={() => {
              if (cite(addContext, sessionId, context)) done()
            }}
            more={{
              label: QUOTE_ELSEWHERE,
              pick: () => {
                done()
                quoteElsewhere(sessionId, context)
              },
            }}
          />
        )}
      </SelectionOffer>
    </>
  )
}
