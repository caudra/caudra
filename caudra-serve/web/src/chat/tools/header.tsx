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
import { Clock } from "#web/chat/clock-leaf"
import { keepFoldInSight, measureHeader, STICKY_HEADER } from "#web/chat/sticky"
import { DecisionChips } from "#web/chat/tools/decisions"
import { BLANK_CLOCK, EARLY_NOTE, PROVENANCE_LABELS, type HeaderClock, type HeaderParts } from "@/chat/tools/model"
import type { Decision, Execution } from "@/chat/types"
import { cn } from "#web/lib/utils"
import "#web/chat/tools/tools.css"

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
  if (clock === null) return null
  if (clock === BLANK_CLOCK) return <span className="tool-clock" data-still />
  return "since" in clock ? <Clock since={clock.since} className="tool-clock" /> : <span className="tool-clock" data-still>{formatElapsed(clock.ms)}</span>
}

/** One line naming a call, the same wherever a call is named: chevron,
 * state, icon, verb, target, why it stands there, what it holds, chips, then
 * outside the toggle its details, and its time. Every slot keeps its width as
 * the state changes, so nothing moves sideways. On the timeline it pins while
 * its row, a `STICKY_SCOPE`, is in sight. */
export function ToolHeader({
  parts,
  icon: Icon,
  open,
  onToggle,
  details,
  decisions,
  action,
}: {
  parts: HeaderParts
  icon: LucideIcon
  open: boolean
  onToggle: () => void
  /** The row's ⋮, at the end of the line or in the gutter in front of it. */
  details?: ReactNode
  decisions?: readonly Decision[]
  /** A control beside the line, such as the way to an open approval. */
  action?: ReactNode
}) {
  return (
    <div ref={measureHeader} className={`tool-header ${STICKY_HEADER}`} data-tone={parts.tone ?? undefined} data-has-action={action ? true : undefined}>
      <button
        type="button"
        className="tool-toggle"
        aria-expanded={open}
        onClick={(event) => {
          if (open) keepFoldInSight(event.currentTarget)
          onToggle()
        }}
      >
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
      {details}
      {action}
      <DecisionChips decisions={decisions} />
      <ClockColumn clock={parts.clock} />
    </div>
  )
}
