import {
  CheckIcon,
  ChevronRightIcon,
  CircleDashedIcon,
  CircleHelpIcon,
  CircleIcon,
  HandIcon,
  MinusIcon,
  SquareIcon,
  TriangleAlertIcon,
  XIcon,
  type LucideIcon,
} from "lucide-react"
import type { ReactNode } from "react"

import { formatElapsed } from "@/chat/clock"
import { Clock } from "@/chat/clock-leaf"
import { CountDetails } from "@/chat/count-details"
import { EARLY_NOTE, estimateText, PROVENANCE_LABELS, RESULT_TOKENS, resultFacts, type HeaderClock, type HeaderParts } from "@/chat/tools/model"
import type { Execution } from "@/chat/types"
import { cn } from "@/lib/utils"
import "@/chat/tools/tools.css"

/** The glyph each settled or waiting state draws; running and stopping draw the spinner. */
const STATE_ICONS: Partial<Record<Execution, LucideIcon>> = {
  drafting: CircleDashedIcon,
  queued: CircleIcon,
  awaitingApproval: HandIcon,
  succeeded: CheckIcon,
  failed: XIcon,
  cancelled: SquareIcon,
  unknown: CircleHelpIcon,
}

/** A call's state in a slot that never changes width, named for screen
 * readers. A finished call that went wrong draws a warning, never a check,
 * and one the response left behind a dash, never a cross. `icon` draws in
 * place of the state's own glyph. */
export function StateSlot({ execution, label, problem = false, abandoned = false, icon }: { execution: Execution; label: string; problem?: boolean; abandoned?: boolean; icon?: LucideIcon }) {
  const Icon = abandoned ? MinusIcon : problem ? TriangleAlertIcon : (icon ?? STATE_ICONS[execution])
  return (
    <span className="tool-state" role="img" aria-label={label} data-execution={execution} data-problem={problem || undefined} data-abandoned={abandoned || undefined}>
      {Icon ? <Icon aria-hidden /> : <span className="tool-spinner" aria-hidden />}
    </span>
  )
}

/** Why a call stands where it does. Only what follows its first word
 * ellipsizes, so a line too short for all of it still says how the call went
 * ("Finished, th…"), with the whole text in `title`. */
export function Qualifier({ text, hidden }: { text: string; hidden: boolean }) {
  const space = text.indexOf(" ")
  const lead = space < 0 ? text.length : space
  return (
    <span className="tool-qualifier" title={text} aria-hidden={hidden || undefined}>
      <span>{text.slice(0, lead)}</span>
      <span className="tool-qualifier-rest">{text.slice(lead)}</span>
    </span>
  )
}

function ClockColumn({ clock }: { clock: HeaderClock }) {
  if (clock === null) return <span className="tool-clock" />
  return "since" in clock ? <Clock since={clock.since} className="tool-clock" /> : <span className="tool-clock">{formatElapsed(clock.ms)}</span>
}

/** One line naming a call, the same wherever a call is named: chevron,
 * state, icon, verb, target, why it stands there, what it holds, chips, then
 * outside the toggle the result's token estimate, and its time. Every slot
 * keeps its width as the state changes, so nothing moves sideways. */
export function ToolHeader({
  parts,
  icon: Icon,
  open,
  onToggle,
  action,
}: {
  parts: HeaderParts
  icon: LucideIcon
  open: boolean
  onToggle: () => void
  /** A control beside the line, such as the way to an open approval. */
  action?: ReactNode
}) {
  return (
    <div className="tool-header" data-tone={parts.tone ?? undefined} data-has-action={action ? true : undefined}>
      <button type="button" className="tool-toggle" aria-expanded={open} onClick={onToggle}>
        <ChevronRightIcon className="tool-chevron" aria-hidden />
        <StateSlot execution={parts.execution} label={parts.state} problem={parts.problem !== null} abandoned={parts.abandoned} />
        <Icon className="tool-icon" aria-hidden />
        <span className="tool-verb">{parts.verb}</span>
        <span className={cn("tool-target", parts.literal && "font-mono")}>{parts.target}</span>
        {parts.qualifier && (
          <Qualifier text={parts.qualifier} hidden={parts.qualifier === parts.state} />
        )}
        {parts.annotation && <span className="tool-annotation">{parts.annotation}</span>}
        {parts.chips.map((chip) => (
          <span key={chip} className="tool-chip" data-chip={chip} title={EARLY_NOTE}>
            {PROVENANCE_LABELS[chip]}
          </span>
        ))}
      </button>
      {parts.resultTokens !== null && (
        <CountDetails title={RESULT_TOKENS} facts={resultFacts(parts.resultTokens)} className="tool-estimate" testId="result-tokens">
          {estimateText(parts.resultTokens)}
        </CountDetails>
      )}
      {action}
      <ClockColumn clock={parts.clock} />
    </div>
  )
}
