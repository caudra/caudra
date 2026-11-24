import { cn } from "cn"
import { Fragment } from "react"

import { HoverCard, HoverCardContent, HoverCardTrigger } from "#web/components/ui/hover-card"
import { TODO_STATUS_LABELS } from "@/chat/todos/model"
import { TodoRow } from "#web/chat/todos/row"
import { planLabel, planProgress, planSteps, stepPosition, type PlanLine, type PlanStep } from "@/sessions/organization"
import "#web/sessions/plan-line.css"

/** How long a pointer rests on a step before its card opens. */
export const STEP_CARD_DELAY_MS = 150
const PULSE = "animate-pulse motion-reduce:animate-none"

function Dot({ step }: { step: PlanStep }) {
  return <span className={cn("plan-dot", step.status === "in_progress" && PULSE)} data-status={step.status} />
}

function StepCard({ line, index }: { line: PlanLine; index: number }) {
  const step = line.steps[index]!
  return (
    <div className="flex flex-col gap-1 text-xs" data-testid="plan-step-card">
      <p className="text-muted-foreground tabular-nums">
        {stepPosition(line, index)} · {TODO_STATUS_LABELS[step.status]}
      </p>
      <ul>
        <TodoRow todo={{ content: step.text, status: step.status }} />
      </ul>
    </div>
  )
}

function Step({ line, index, hover }: { line: PlanLine; index: number; hover: boolean }) {
  const dot = (
    <span className="plan-step" data-testid="plan-dot" data-status={line.steps[index]!.status}>
      <Dot step={line.steps[index]!} />
    </span>
  )
  if (!hover) return dot
  return (
    <HoverCard openDelay={STEP_CARD_DELAY_MS} closeDelay={0}>
      <HoverCardTrigger asChild>{dot}</HoverCardTrigger>
      <HoverCardContent side="bottom" sideOffset={4} className="w-60 data-closed:animate-none">
        <StepCard line={line} index={index} />
      </HoverCardContent>
    </HoverCard>
  )
}

/** A plan as a line of dots, one per step, joined where the steps were done
 * one after another, and how many are done at its end. With `hover`, a
 * pointer that rests on a dot opens that step's card, and `onEnter` hears the
 * pointer reach the line. */
export function PlanDots({ line, hover, onEnter }: { line: PlanLine; hover: boolean; onEnter?: () => void }) {
  return (
    <span className="plan-line" role="img" aria-label={planLabel(line)} data-testid="session-plan-line" onPointerEnter={onEnter}>
      {line.before > 0 && <span className="plan-more" aria-hidden>+{line.before}</span>}
      {line.steps.map((_, index) => (
        <Fragment key={index}>
          {index > 0 && (
            <span aria-hidden className="plan-link" data-done={line.steps[index - 1]!.status === "completed" || undefined} />
          )}
          <Step line={line} index={index} hover={hover} />
        </Fragment>
      ))}
      {line.after > 0 && <span className="plan-more" aria-hidden>+{line.after}</span>}
      <span className="ml-1.5 shrink-0 tabular-nums" aria-hidden data-testid="session-plan">
        {planSteps(line.done, line.total)}
      </span>
    </span>
  )
}

/** A plan as a list of its steps, each on a rail that joins them, the done ones in green. */
export function PlanLineage({ line }: { line: PlanLine }) {
  return (
    <div className="flex flex-col gap-1" data-testid="card-plan">
      <p className="text-muted-foreground tabular-nums" data-testid="card-plan-progress">
        {planProgress(line.done, line.total)}
      </p>
      {line.before > 0 && <p className="text-muted-foreground">+{line.before} earlier</p>}
      <ol className="plan-lineage-steps">
        {line.steps.map((step, index) => (
          <li key={index} className="plan-lineage-step" data-status={step.status}>
            <Dot step={step} />
            <span className="plan-lineage-text line-clamp-2 min-w-0 break-words">
              <span className="sr-only">{TODO_STATUS_LABELS[step.status]}: </span>
              {step.text}
            </span>
          </li>
        ))}
      </ol>
      {line.after > 0 && <p className="text-muted-foreground">+{line.after} later</p>}
    </div>
  )
}
