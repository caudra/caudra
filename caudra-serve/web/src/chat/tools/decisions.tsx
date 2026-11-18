import { createContext, Fragment, useContext } from "react"

import { formatElapsed } from "@/chat/clock"
import { Clock } from "#web/chat/clock-leaf"
import { decisionChips, type DecisionChip } from "@/chat/decisions"
import { ServicesContext } from "@/chat/transcript"
import type { Decision, ToolItem } from "@/chat/types"
import { Popover, PopoverContent, PopoverTrigger } from "#web/components/ui/popover"
import { Sheet, SheetContent, SheetTitle, SheetTrigger } from "#web/components/ui/sheet"
import { usePhoneLayout, useCoarsePointer } from "#web/hooks/use-mobile"

type Props = { decisions?: readonly Decision[] }
export const CallDecisionContext = createContext<Pick<ToolItem, "id" | "decisions"> | null>(null)

export function DecisionDetails({ decisions }: Props) {
  if (useContext(ServicesContext).showDecisions === false || !decisions?.length) return null
  return <ul aria-label="Decision details" className="grid gap-2 text-xs wrap-anywhere">
    {decisions.map((d, index) => <li key={index}>
      <strong>{d.state === "settled" && d.outcome === "shadow" && "shadow · "}{d.label} · {d.state === "settled" ? d.summary : d.state === "quiet" ? [d.cause, d.chip].filter(Boolean).join(" · ") : `${d.chip}…`}</strong>
      {d.state === "pending" ? d.since !== null && <> <Clock since={d.since} /></> : <>
        {d.took !== undefined && <span> · took {formatElapsed(d.took)}</span>}
        {d.state === "settled" && d.screening && <div>Screening: {d.screening.replaceAll("_", " ")}</div>}
        {d.details.map((line, i) => <div key={i} className="font-mono whitespace-pre-wrap">{line}</div>)}
      </>}
    </li>)}
  </ul>
}

function Chip({ chip }: { chip: DecisionChip }) {
  return <span className="tool-chip" data-tone={chip.tone}>
    {chip.tone === "pending" ? <span className="tool-spinner" /> : "◆"} {chip.words}
    {chip.since != null ? <> <Clock since={chip.since} /></> : chip.took !== undefined && ` ${formatElapsed(chip.took)}`}
  </span>
}

function DecisionButton({ decisions, warnings }: { decisions: readonly Decision[]; warnings?: boolean }) {
  const phone = usePhoneLayout()
  const coarse = useCoarsePointer()
  const chips: DecisionChip[] = warnings ? [{ words: `${decisions.length} warning${decisions.length === 1 ? "" : "s"}`, tone: "loud" }] : decisionChips(decisions, phone || coarse)
  const button = <button type="button" className="decision-chips" aria-label={`${decisions.length} decision${decisions.length === 1 ? "" : "s"}: ${decisions.map(d => d.chip).join(", ")}`}>
    {chips.map((chip, i) => <Fragment key={i}>{i > 0 && " · "}<Chip chip={chip} /></Fragment>)}
  </button>
  const details = <DecisionDetails decisions={decisions} />
  return <>
    {phone || coarse ? <Sheet><SheetTrigger asChild>{button}</SheetTrigger><SheetContent side="bottom" aria-describedby={undefined} className="max-h-[80dvh] overflow-y-auto p-4"><SheetTitle>Decisions</SheetTitle>{details}</SheetContent></Sheet>
      : <Popover><PopoverTrigger asChild>{button}</PopoverTrigger><PopoverContent align="end" aria-label="Decisions" className="overflow-y-auto">{details}</PopoverContent></Popover>}
    <span className="sr-only" aria-live="polite" aria-relevant="additions text">{decisions.map((d, i) => d.state !== "pending" && <span key={i}>{d.label}: {d.chip}. </span>)}</span>
  </>
}

export function DecisionChips({ decisions, warnings }: Props & { warnings?: boolean }) {
  if (useContext(ServicesContext).showDecisions === false || !decisions?.length) return null
  return <DecisionButton decisions={decisions} warnings={warnings} />
}
