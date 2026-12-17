import { useId, useLayoutEffect, useRef, useState } from "react"

import { percentOf, rateLabel, type PrefillProgress } from "@/chat/prefill"
import { formatTokens } from "@/chat/turn/facts"
import { Popover, PopoverAnchor, PopoverContent } from "#web/components/ui/popover"
import { PREFILL_FACTS, PROCESSING_PROMPT, prefillText } from "@/status/prefill-words"
import "#web/status/strip.css"
import { moveKeyboardTo } from "#web/lib/soft-keyboard"

const PERCENT = 100
const MOUSE = "mouse"
/** Keeps the details clear of the screen's edges on a phone. */
const EDGE_PX = 8
/** The pane whose prompt field takes focus when the bar holding it goes. */
const PANE = '[data-testid="child-view"], [data-testid="parent-lane"]'
const FIELD = '[data-testid="prompt"], [data-testid="child-composer"] textarea'

function share(part: number, total: number): number {
  return total > 0 ? Math.min(PERCENT, (part / total) * PERCENT) : 0
}

function Fact({ label, value }: { label: string; value: string }) {
  return (
    <>
      <dt>{label}</dt>
      <dd>{value}</dd>
    </>
  )
}

/** How far the provider has read the prompt: a bar with the cached share
 * apart from the share read now, the counts, and the read rate once two
 * samples measured one. The rate gives way first, then the label, which the
 * bar's name repeats, then the counts; the bar always shows. Hover or focus
 * on the bar shows the exact counts above it, clear of the composer. Focus on
 * the bar moves to the pane's prompt field when the bar goes. */
export function PrefillMeter({ progress, perSecond }: { progress: PrefillProgress; perSecond: number | null }) {
  const { processed, total, cache } = progress
  const bar = useRef<HTMLSpanElement>(null)
  const cached = useRef<HTMLSpanElement>(null)
  const read = useRef<HTMLSpanElement>(null)
  const [hovered, setHovered] = useState(false)
  const [focused, setFocused] = useState(false)
  const details = useId()
  const cachedShare = share(Math.min(cache, processed), total)
  const readShare = share(processed, total)
  useLayoutEffect(() => {
    cached.current!.style.width = `${cachedShare}%`
    read.current!.style.insetInlineStart = `${cachedShare}%`
    read.current!.style.width = `${readShare - cachedShare}%`
  }, [cachedShare, readShare])
  useLayoutEffect(() => {
    const node = bar.current!
    return () => {
      if (document.activeElement === node) moveKeyboardTo(node.closest(PANE)?.querySelector<HTMLElement>(FIELD))
    }
  }, [])
  const open = hovered || focused
  const [offset, setOffset] = useState(EDGE_PX)
  useLayoutEffect(() => {
    if (!open) return
    const meter = bar.current!.parentElement!
    const composer = meter.closest('[data-testid="composer"]')
    if (!composer) return
    const measure = () => setOffset(EDGE_PX + meter.getBoundingClientRect().top - composer.getBoundingClientRect().top)
    measure()
    const observer = new ResizeObserver(measure)
    observer.observe(composer)
    return () => observer.disconnect()
  }, [open])
  const rate = perSecond === null ? null : rateLabel(perSecond)
  return (
    <Popover
      open={open}
      onOpenChange={(next) => {
        if (next) return
        setHovered(false)
        setFocused(false)
      }}
    >
      <PopoverAnchor asChild>
        <span className="status-prefill" data-testid="prefill">
          <span className="status-prefill-label">{PROCESSING_PROMPT}</span>
          <span
            ref={bar}
            role="progressbar"
            tabIndex={0}
            aria-label={PROCESSING_PROMPT}
            aria-valuemin={0}
            aria-valuemax={PERCENT}
            aria-valuenow={percentOf(processed, total)}
            aria-valuetext={prefillText(progress)}
            aria-describedby={open ? details : undefined}
            className="status-prefill-bar"
            data-testid="prefill-bar"
            onPointerEnter={(event) => event.pointerType === MOUSE && setHovered(true)}
            onPointerLeave={(event) => event.pointerType === MOUSE && setHovered(false)}
            onFocus={() => setFocused(true)}
            onBlur={() => setFocused(false)}
          >
            <span ref={cached} className="status-prefill-cached" data-testid="prefill-cached" />
            <span ref={read} className="status-prefill-read" data-testid="prefill-read" />
          </span>
          <span className="status-prefill-counts" data-testid="prefill-counts">
            {formatTokens(processed)} / {formatTokens(total)}
          </span>
          {rate !== null && (
            <span className="status-prefill-rate" data-testid="prefill-rate">
              {rate}
            </span>
          )}
        </span>
      </PopoverAnchor>
      <PopoverContent
        id={details}
        role="tooltip"
        side="top"
        sideOffset={offset}
        align="start"
        collisionPadding={EDGE_PX}
        className="w-56 p-3 text-xs"
        data-testid="prefill-details"
        onOpenAutoFocus={(event) => event.preventDefault()}
        onCloseAutoFocus={(event) => event.preventDefault()}
      >
        <dl className="status-details">
          <Fact label={PREFILL_FACTS.processed} value={processed.toLocaleString()} />
          <Fact label={PREFILL_FACTS.total} value={total.toLocaleString()} />
          <Fact label={PREFILL_FACTS.cached} value={cache.toLocaleString()} />
          {rate !== null && <Fact label={PREFILL_FACTS.rate} value={rate} />}
        </dl>
      </PopoverContent>
    </Popover>
  )
}
