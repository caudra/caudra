import { cn } from "cn"
import { AtSignIcon, CableIcon, CircleCheckIcon, CircleDashedIcon, CircleXIcon, ClockIcon, GlobeIcon, KeyRoundIcon, LoaderCircleIcon, ShieldCheckIcon, type LucideIcon } from "lucide-react"

import { STEP_LABELS, STEP_STATES, type ConnectStep, type StepId, type StepState } from "@/connect/progress"

const STEP_ICONS: Record<StepId, LucideIcon> = {
  register: KeyRoundIcon,
  tunnel: CableIcon,
  address: AtSignIcon,
  certificate: ShieldCheckIcon,
  online: GlobeIcon,
}
const GLYPHS: Record<StepState, { icon: LucideIcon; className: string }> = {
  done: { icon: CircleCheckIcon, className: "text-emerald-600 dark:text-emerald-400" },
  active: { icon: LoaderCircleIcon, className: "animate-spin text-primary motion-reduce:animate-none" },
  pending: { icon: CircleDashedIcon, className: "text-muted-foreground/60" },
  waiting: { icon: ClockIcon, className: "text-amber-600 dark:text-amber-400" },
  error: { icon: CircleXIcon, className: "text-destructive" },
}
const STEPS_LABEL = "Setup steps"

/** The state's icon, which pops in each time the state changes. */
function StepGlyph({ state, className }: { state: StepState; className?: string }) {
  const { icon: Icon, className: tone } = GLYPHS[state]
  return (
    <span key={state} className="flex animate-in fade-in-0 zoom-in-75 duration-200 motion-reduce:animate-none">
      <Icon aria-hidden className={cn(tone, className)} />
    </span>
  )
}

function joined(previous: ConnectStep | undefined): string {
  return previous?.state === "done" ? "bg-emerald-500/60" : "bg-border"
}

/** Each step on a line of its own, with what it waits on or why it failed. */
export function ConnectSteps({ steps }: { steps: ConnectStep[] }) {
  return (
    <ol aria-label={STEPS_LABEL} className="flex flex-col" data-testid="connect-steps">
      {steps.map((step, index) => {
        const Icon = STEP_ICONS[step.id]
        const last = index === steps.length - 1
        return (
          <li key={step.id} className="flex gap-3" data-testid="connect-step" data-step={step.id} data-state={step.state}>
            <div className="flex flex-col items-center">
              <span className="flex size-6 shrink-0 items-center justify-center rounded-full border bg-background">
                <StepGlyph state={step.state} className="size-4" />
              </span>
              {!last && <span aria-hidden className={cn("my-1 w-px flex-1 transition-colors duration-300 motion-reduce:transition-none", joined(step))} />}
            </div>
            <div className={cn("flex min-w-0 flex-1 flex-col gap-0.5 pt-0.5", !last && "pb-3")}>
              <span className={cn("flex items-center gap-1.5 text-sm", step.state === "pending" ? "text-muted-foreground" : "font-medium")}>
                <Icon aria-hidden className="size-3.5 shrink-0 text-muted-foreground" />
                {STEP_LABELS[step.id]}
                <span className="sr-only">: {STEP_STATES[step.state]}</span>
              </span>
              {step.detail && (
                <span className={cn("text-xs break-words", step.state === "error" ? "text-destructive" : "text-muted-foreground")}>{step.detail}</span>
              )}
            </div>
          </li>
        )
      })}
    </ol>
  )
}

/** The steps as one row of icons, then the first step not yet done. */
export function ConnectStepsInline({ steps }: { steps: ConnectStep[] }) {
  const current = steps.find(({ state }) => state !== "done")
  return (
    <div className="flex min-w-0 items-center gap-2.5 animate-in fade-in-0 slide-in-from-top-1 duration-200 motion-reduce:animate-none" data-testid="connect-progress">
      <ol aria-label={STEPS_LABEL} className="flex shrink-0 items-center">
        {steps.map((step, index) => (
          <li key={step.id} className="flex items-center" title={`${STEP_LABELS[step.id]}: ${STEP_STATES[step.state]}`} data-step={step.id} data-state={step.state}>
            {index > 0 && <span aria-hidden className={cn("h-px w-3 transition-colors duration-300 motion-reduce:transition-none", joined(steps[index - 1]))} />}
            <StepGlyph state={step.state} className="size-4" />
            <span className="sr-only">{STEP_LABELS[step.id]}: {STEP_STATES[step.state]}</span>
          </li>
        ))}
      </ol>
      {current && (
        <span key={current.id} className={cn("min-w-0 text-xs leading-tight animate-in fade-in-0 duration-200 motion-reduce:animate-none", current.state === "error" ? "text-destructive" : "text-muted-foreground")} data-testid="connect-current-step">
          {STEP_LABELS[current.id]}
        </span>
      )}
    </div>
  )
}
