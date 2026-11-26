import { cn } from "cn"
import { Fragment, useLayoutEffect, useRef, useState, type CSSProperties, type ReactNode } from "react"

import { HoverCard, HoverCardContent, HoverCardTrigger } from "#web/components/ui/hover-card"
import { TODO_STATUS_LABELS } from "@/chat/todos/model"
import { TodoRow } from "#web/chat/todos/row"
import {
  hiddenSteps,
  lineageWindow,
  planLabel,
  planProgress,
  planSteps,
  planWindow,
  stackMarks,
  stepPosition,
  stepRange,
  type HiddenSteps,
  type PlanLine,
  type PlanMark,
  type PlanMetrics,
  type PlanWindow,
} from "@/sessions/organization"
import "#web/sessions/plan-line.css"

/** How long a pointer rests on a step before its card opens. */
export const STEP_CARD_DELAY_MS = 150
/** The most dots a stack of hidden steps draws. */
export const MAX_STACK_DOTS = 3
const DOT_PX = 7
const STACK_STEP_PX = 3
export const PLAN_METRICS: PlanMetrics = { dot: DOT_PX, link: 8, stack: DOT_PX + (MAX_STACK_DOTS - 1) * STACK_STEP_PX }
const METRIC_VARIABLES = {
  "--plan-dot": `${PLAN_METRICS.dot}px`,
  "--plan-link": `${PLAN_METRICS.link}px`,
  "--plan-stack-step": `${STACK_STEP_PX}px`,
} as CSSProperties
const PULSE = "animate-pulse motion-reduce:animate-none"

type Side = "before" | "after"

function Dot({ status, layer }: { status: PlanMark; layer?: number }) {
  return (
    <span
      className={cn("plan-dot", status === "in_progress" && PULSE)}
      data-status={status}
      style={layer === undefined ? undefined : { zIndex: layer }}
    />
  )
}

function Link({ done }: { done: boolean }) {
  return <span aria-hidden className="plan-link" data-done={done || undefined} />
}

function Card({ trigger, hover, children }: { trigger: ReactNode; hover: boolean; children: ReactNode }) {
  if (!hover) return trigger
  return (
    <HoverCard openDelay={STEP_CARD_DELAY_MS} closeDelay={0}>
      <HoverCardTrigger asChild>{trigger}</HoverCardTrigger>
      <HoverCardContent side="bottom" sideOffset={4} className="w-60 data-closed:animate-none">
        {children}
      </HoverCardContent>
    </HoverCard>
  )
}

function Step({ line, index, hover }: { line: PlanLine; index: number; hover: boolean }) {
  const step = line.steps[index]!
  return (
    <Card
      hover={hover}
      trigger={
        <span className="plan-step" data-testid="plan-dot" data-status={step.status}>
          <Dot status={step.status} />
        </span>
      }
    >
      <div className="flex flex-col gap-1 text-xs" data-testid="plan-step-card">
        <p className="text-muted-foreground tabular-nums">
          {stepPosition(line, index)} · {TODO_STATUS_LABELS[step.status]}
        </p>
        <ul>
          <TodoRow todo={{ content: step.text, status: step.status }} />
        </ul>
      </div>
    </Card>
  )
}

function Stack({ line, hidden, side, hover }: { line: PlanLine; hidden: HiddenSteps; side: Side; hover: boolean }) {
  const marks = stackMarks(hidden, side, MAX_STACK_DOTS)
  const drawn = side === "before" ? marks.toReversed() : marks
  const unseen = hidden.unknown > 0 && (
    <p className="text-muted-foreground">
      {hidden.unknown} {side === "before" ? "earlier" : "later"}
    </p>
  )
  return (
    <Card
      hover={hover}
      trigger={
        <span className="plan-stack" data-testid="plan-stack" data-side={side}>
          {drawn.map((mark, index) => (
            <Dot key={index} status={mark} layer={side === "before" ? index : drawn.length - index} />
          ))}
        </span>
      }
    >
      <div className="flex flex-col gap-1 text-xs" data-testid="plan-stack-card">
        <p className="text-muted-foreground tabular-nums">{stepRange(hidden.from, hidden.to, line.total)}</p>
        {side === "before" && unseen}
        {hidden.steps.length > 0 && (
          <ul className="max-h-64 overflow-y-auto">
            {hidden.steps.map((step, index) => (
              <TodoRow key={index} todo={{ content: step.text, status: step.status }} />
            ))}
          </ul>
        )}
        {side === "after" && unseen}
      </div>
    </Card>
  )
}

/** The window of `line` its element has room for, refitted as the element
 * resizes. It changes only when the steps it shows do. */
function useFittedWindow(line: PlanLine) {
  const element = useRef<HTMLSpanElement>(null)
  const count = useRef<HTMLSpanElement>(null)
  const [fitted, setFitted] = useState(() => ({ line, room: 0, range: planWindow(line, 0, PLAN_METRICS) }))
  useLayoutEffect(() => {
    const fit = () => {
      const room = element.current!.clientWidth - count.current!.offsetWidth
      const range = planWindow(line, room, PLAN_METRICS)
      setFitted((shown) =>
        shown.line === line && shown.range.first === range.first && shown.range.count === range.count ? shown : { line, room, range }
      )
    }
    fit()
    const observer = new ResizeObserver(fit)
    observer.observe(element.current!)
    return () => observer.disconnect()
  }, [line])
  const range = fitted.line === line ? fitted.range : planWindow(line, fitted.room, PLAN_METRICS)
  return { element, count, range }
}

function linkDone(line: PlanLine, index: number): boolean {
  return line.steps[index]?.status === "completed"
}

/** A plan as a line of dots around the step in focus, as many as its width
 * holds, joined where the steps were done one after another. A stack at
 * either end stands for the steps that do not fit, and how many are done ends
 * the line. With `hover`, a pointer that rests on a dot or a stack opens a
 * card of its steps, and `onEnter` hears the pointer reach the line. */
export function PlanDots({ line, hover, onEnter }: { line: PlanLine; hover: boolean; onEnter?: () => void }) {
  const { element, count, range } = useFittedWindow(line)
  const before = hiddenSteps(line, range, "before")
  const after = hiddenSteps(line, range, "after")
  const shown = Array.from({ length: range.count }, (_, offset) => range.first + offset)
  return (
    <span
      ref={element}
      className="plan-line"
      style={METRIC_VARIABLES}
      role="img"
      aria-label={planLabel(line)}
      data-testid="session-plan-line"
      onPointerEnter={onEnter}
    >
      {before && (
        <>
          <Stack line={line} hidden={before} side="before" hover={hover} />
          <Link done={linkDone(line, range.first - 1)} />
        </>
      )}
      {shown.map((index) => (
        <Fragment key={index}>
          {index > range.first && <Link done={linkDone(line, index - 1)} />}
          <Step line={line} index={index} hover={hover} />
        </Fragment>
      ))}
      {after && (
        <>
          <Link done={linkDone(line, range.first + range.count - 1)} />
          <Stack line={line} hidden={after} side="after" hover={hover} />
        </>
      )}
      <span ref={count} className="shrink-0 pl-1.5 tabular-nums" aria-hidden data-testid="session-plan">
        {planSteps(line.done, line.total)}
      </span>
    </span>
  )
}

function hiddenCount(hidden: HiddenSteps | null): number {
  return hidden === null ? 0 : hidden.to - hidden.from + 1
}

/** A plan as a list of the steps around the one in focus, each on a rail
 * that joins them, the done ones in green. */
export function PlanLineage({ line }: { line: PlanLine }) {
  const range: PlanWindow = lineageWindow(line)
  const earlier = hiddenCount(hiddenSteps(line, range, "before"))
  const later = hiddenCount(hiddenSteps(line, range, "after"))
  return (
    <div className="flex flex-col gap-1" data-testid="card-plan">
      <p className="text-muted-foreground tabular-nums" data-testid="card-plan-progress">
        {planProgress(line.done, line.total)}
      </p>
      {earlier > 0 && <p className="text-muted-foreground">+{earlier} earlier</p>}
      <ol className="plan-lineage-steps">
        {line.steps.slice(range.first, range.first + range.count).map((step, index) => (
          <li key={index} className="plan-lineage-step" data-status={step.status}>
            <Dot status={step.status} />
            <span className="plan-lineage-text line-clamp-2 min-w-0 break-words">
              <span className="sr-only">{TODO_STATUS_LABELS[step.status]}: </span>
              {step.text}
            </span>
          </li>
        ))}
      </ol>
      {later > 0 && <p className="text-muted-foreground">+{later} later</p>}
    </div>
  )
}
