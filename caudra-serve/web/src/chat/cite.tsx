import { TextQuoteIcon } from "lucide-react"
import { useEffect, useState } from "react"
import { createPortal } from "react-dom"
import { toast } from "sonner"

import {
  CITE_KEYS,
  NOTHING_TO_CITE,
  citedRange,
  selectedContext
} from "#web/chat/cite-source"
import { CITE_LABEL, CITED_OUT_OF_VIEW } from "@/chat/cite-words"
import type { Context } from "@/composer/draft"
import { Button } from "#web/components/ui/button"
import { COARSE_POINTER } from "#web/lib/soft-keyboard"
import { useApp } from "@/store"

const CITE_OFFER = "[data-cite-offer]"
const COMPOSER = ".composer"
const OFFER_GAP_PX = 8
const OFFER_WIDTH_PX = 184
const OFFER_HEIGHT_PX = 44

interface Offer {
  context: Context
  top: number
  left: number
}

function offerAt(): Offer | null {
  const cited = citedRange()
  if (!cited) return null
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

export function CiteSelection({ sessionId }: { sessionId: string }) {
  const addContext = useApp((state) => state.addContext)
  const [offer, setOffer] = useState<Offer | null>(null)
  useEffect(() => {
    let pressed = false
    let offered = false
    let frame = 0
    const show = () => {
      const next = pressed ? null : offerAt()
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
    <Button
      type="button"
      size="sm"
      variant="secondary"
      data-cite-offer
      className="fixed z-50 h-9 border shadow-md animate-in fade-in zoom-in-95 duration-150"
      style={{ top: offer.top, left: offer.left }}
      title={`${CITE_LABEL} (${CITE_KEYS})`}
      onPointerDown={(event) => event.preventDefault()}
      onClick={() => {
        if (cite(addContext, sessionId, offer.context)) setOffer(null)
      }}
    >
      <TextQuoteIcon />
      {CITE_LABEL}
    </Button>,
    document.body
  )
}
