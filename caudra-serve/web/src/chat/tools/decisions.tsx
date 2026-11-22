import { createContext, Fragment, useContext, useEffect, useRef, useState, type PointerEvent } from "react"

import { formatElapsed } from "@/chat/clock"
import { Clock } from "#web/chat/clock-leaf"
import { DECISION_DETAILS, decisionChips, decisionHeadline, DECISIONS_TITLE, decisionsLabel, decisionTone, screeningTag, SHADOW_TAG, warningChips, type DecisionChip } from "@/chat/decisions"
import { scoreLine } from "@/chat/tools/decision-answers"
import { Meter } from "#web/chat/tools/bodies/decision-answer"
import { ServicesContext } from "@/chat/transcript"
import type { Decision, ToolItem } from "@/chat/types"
import { Popover, PopoverContent, PopoverTrigger } from "#web/components/ui/popover"
import { Sheet, SheetContent, SheetTitle, SheetTrigger } from "#web/components/ui/sheet"
import { usePhoneLayout, useCoarsePointer } from "#web/hooks/use-mobile"

export const HOVER_OPEN_MS = 150
export const HOVER_CLOSE_MS = 200
const MOUSE = "mouse"

type Props = { decisions?: readonly Decision[] }
export const CallDecisionContext = createContext<Pick<ToolItem, "key" | "id" | "decisions"> | null>(null)

function DetailLine({ text }: { text: string }) {
  const scored = scoreLine(text)
  if (!scored) return <li className="decision-line">{text}</li>
  return (
    <li className="decision-scored" data-missed={scored.missed || undefined}>
      <Meter value={scored.score} bright={!scored.missed} />
      <span className="decision-percent">{scored.score.toFixed(2)}</span>
      <span className="decision-scored-label">{scored.label}</span>
      {scored.verdict && <span className="decision-tag">{scored.verdict}</span>}
    </li>
  )
}

function DecisionDetail({ decision }: { decision: Decision }) {
  const tone = decisionTone(decision)
  const headline = decisionHeadline(decision)
  const details = decision.state === "pending" ? [] : decision.details
  return (
    <li className="decision-detail" data-tone={tone}>
      <div className="decision-detail-head">
        {decision.state === "pending" ? <span className="tool-spinner" /> : <span className="decision-dot" aria-hidden />}
        <span className="decision-detail-label">{decision.label}</span>
        {decision.state === "settled" && decision.outcome === "shadow" && <span className="decision-tag">{SHADOW_TAG}</span>}
        {decision.state === "settled" && decision.screening && <span className="decision-tag" data-tone="loud">{screeningTag(decision.screening)}</span>}
        <span className="decision-detail-time">
          {decision.state === "pending" ? decision.since !== null && <Clock since={decision.since} /> : decision.took !== undefined && formatElapsed(decision.took)}
        </span>
      </div>
      <p className="decision-detail-summary">{headline}</p>
      {details.length > 0 && <ul className="decision-lines">{details.map((line, index) => <DetailLine key={index} text={line} />)}</ul>}
    </li>
  )
}

function DecisionDetails({ decisions }: { decisions: readonly Decision[] }) {
  return <ul aria-label={DECISION_DETAILS} className="decision-details">{decisions.map((decision, index) => <DecisionDetail key={index} decision={decision} />)}</ul>
}

function Chip({ chip }: { chip: DecisionChip }) {
  return <span className="tool-chip" data-tone={chip.tone}>
    {chip.tone === "pending" ? <span className="tool-spinner" /> : "◆"} {chip.words}
    {chip.since != null ? <> <Clock since={chip.since} /></> : chip.took !== undefined && ` ${formatElapsed(chip.took)}`}
  </span>
}

/** A popover a mouse opens by resting on its trigger and closes by leaving both
 * the trigger and the popover, which a click keeps open until dismissed. */
function useHoverOpen() {
  const [open, setOpen] = useState(false)
  const hovering = useRef(false)
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined)
  useEffect(() => () => clearTimeout(timer.current), [])
  const after = (next: boolean, ms: number) => {
    clearTimeout(timer.current)
    timer.current = setTimeout(() => setOpen(next), ms)
  }
  const hover = {
    onPointerEnter: (event: PointerEvent) => {
      if (event.pointerType !== MOUSE) return
      if (open) clearTimeout(timer.current)
      else {
        hovering.current = true
        after(true, HOVER_OPEN_MS)
      }
    },
    onPointerLeave: (event: PointerEvent) => {
      if (event.pointerType === MOUSE && hovering.current) after(false, HOVER_CLOSE_MS)
    },
  }
  return {
    open,
    hover,
    hovering,
    onOpenChange: (next: boolean) => {
      clearTimeout(timer.current)
      hovering.current = false
      setOpen(next)
    },
    /** A click on a popover the mouse opened keeps it open rather than closing it. */
    pin: () => {
      if (!open || !hovering.current) return false
      clearTimeout(timer.current)
      hovering.current = false
      return true
    },
  }
}

function DecisionButton({ decisions, warnings }: { decisions: readonly Decision[]; warnings?: boolean }) {
  const phone = usePhoneLayout()
  const coarse = useCoarsePointer()
  const hover = useHoverOpen()
  const counted = phone || coarse
  const chips = warnings ? warningChips(decisions.length) : decisionChips(decisions, counted)
  const label = decisionsLabel(decisions)
  const chipsShown = chips.map((chip, i) => <Fragment key={i}>{i > 0 && " · "}<Chip chip={chip} /></Fragment>)
  const details = <DecisionDetails decisions={decisions} />
  return <>
    {counted ? (
      <Sheet>
        <SheetTrigger asChild><button type="button" className="decision-chips" aria-label={label}>{chipsShown}</button></SheetTrigger>
        <SheetContent side="bottom" aria-describedby={undefined} className="max-h-[80dvh] overflow-y-auto p-4"><SheetTitle>{DECISIONS_TITLE}</SheetTitle>{details}</SheetContent>
      </Sheet>
    ) : (
      <Popover open={hover.open} onOpenChange={hover.onOpenChange}>
        <PopoverTrigger asChild>
          <button type="button" className="decision-chips" aria-label={label} {...hover.hover} onClick={event => { if (hover.pin()) event.preventDefault() }}>{chipsShown}</button>
        </PopoverTrigger>
        <PopoverContent
          align="end"
          aria-label={DECISIONS_TITLE}
          className="w-96 max-w-[calc(100vw-2rem)] overflow-y-auto"
          onOpenAutoFocus={event => { if (hover.hovering.current) event.preventDefault() }}
          {...hover.hover}
        >
          {details}
        </PopoverContent>
      </Popover>
    )}
    <span className="sr-only" aria-live="polite" aria-relevant="additions text">{decisions.map((d, i) => d.state !== "pending" && <span key={i}>{d.label}: {d.chip}. </span>)}</span>
  </>
}

export function DecisionChips({ decisions, warnings }: Props & { warnings?: boolean }) {
  if (useContext(ServicesContext).showDecisions === false || !decisions?.length) return null
  return <DecisionButton decisions={decisions} warnings={warnings} />
}
