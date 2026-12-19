import { useState, type CSSProperties, type FormEvent } from "react"
import { PauseIcon, PlayIcon, SquareIcon, StepForwardIcon } from "lucide-react"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import type { ClientMessage, Driving, RunStep } from "@/browser/schema"
import { Control } from "./control"
import { usePageSize, useRunStep, type PageFeed } from "./use-browser"

export const DRIVING = "Agent is driving. Take over to use the page."
export const STEER = "Steer the agent"
/** `MAX_STEER_CHARS` in `caudra-browser/src/codrive.rs`. */
const MAX_STEER_CHARS = 500
const PERCENT = 100

type RunProps = {
  send: (message: ClientMessage) => void
  unavailable: string | null
}

/** What the user does with the run that drives the tab: pause it, let one step through, resume
 * it, or tell it what to do next. */
export function RunBar({ driving, send, unavailable }: RunProps & { driving: Driving }) {
  return (
    <div className="browser-run" data-testid="browser-run">
      {driving.waiting && (
        <Notice tone="warning" role="status" action={<ResumeControl send={send} unavailable={unavailable} />}>
          {driving.waiting}
        </Notice>
      )}
      <div className="browser-run-bar">
        <span className="browser-run-chip" title={driving.goal}>
          {DRIVING}
        </span>
        <RunControls driving={driving} send={send} unavailable={unavailable} />
        <SteerForm send={send} unavailable={unavailable} />
      </div>
    </div>
  )
}

export function ResumeControl({ send, unavailable }: RunProps) {
  return (
    <Control unavailable={unavailable} onClick={() => send({ type: "resume" })}>
      <PlayIcon />
      <span className="browser-label">Resume</span>
    </Control>
  )
}

/** Pause, or Resume once paused unless the run waits, where its reason offers Resume; Step; and,
 * where `endable`, End, which only a desktop takes. */
export function RunControls({ driving, send, unavailable, endable = false }: RunProps & { driving: Driving; endable?: boolean }) {
  return (
    <>
      {driving.paused ? (
        !driving.waiting && <ResumeControl send={send} unavailable={unavailable} />
      ) : (
        <Control unavailable={unavailable} onClick={() => send({ type: "pause" })}>
          <PauseIcon />
          <span className="browser-label">Pause</span>
        </Control>
      )}
      <Control unavailable={unavailable} onClick={() => send({ type: "step" })}>
        <StepForwardIcon />
        <span className="browser-label">Step</span>
      </Control>
      {endable && (
        <Control unavailable={unavailable} onClick={() => send({ type: "endRun" })}>
          <SquareIcon />
          <span className="browser-label">End</span>
        </Control>
      )}
    </>
  )
}

/** Tells the run what to do next, then `sent`. */
export function SteerForm({ send, unavailable, sent }: RunProps & { sent?: () => void }) {
  const [text, setText] = useState("")
  const steer = (event: FormEvent) => {
    event.preventDefault()
    const trimmed = text.trim()
    if (!trimmed || unavailable) return
    send({ type: "steer", text: trimmed })
    setText("")
    sent?.()
  }
  return (
    <form className="browser-run-steer" onSubmit={steer}>
      <Input
        aria-label={STEER}
        placeholder={STEER}
        value={text}
        maxLength={MAX_STEER_CHARS}
        onChange={(event) => setText(event.target.value)}
        autoComplete="off"
      />
      <Button type="submit" size="sm" variant="outline" disabled={!text.trim() || !!unavailable}>
        Send
      </Button>
    </form>
  )
}

const percent = (part: number, whole: number) => `${(part / whole) * PERCENT}%`

/** The element the run is about to act on, and the likeliest actions it weighed, over the page.
 * It takes the box the screencast canvas takes, so the target stays on its element while the page
 * fills less than the stage. */
export function RunStepOverlay({ feed, tab, run }: { feed: PageFeed; tab: string; run: string }) {
  const step = useRunStep(feed, tab, run)
  const size = usePageSize(feed)
  if (!step) return null
  return <RunStepView step={step} size={size} />
}

/** `step` over a screen of `size`, in the box `fit` gives it, else the full width of the stage. */
export function RunStepView({
  step,
  size,
  fit
}: {
  step: RunStep
  size: { width: number; height: number } | null
  fit?: CSSProperties
}) {
  const target = step.status === "acting" ? step.target : null
  return (
    <div
      className="browser-run-overlay"
      data-testid="browser-run-step"
      data-status={step.status}
      style={size ? { aspectRatio: `${size.width} / ${size.height}`, ...fit } : { height: "100%" }}
    >
      {target && size && (
        <div
          className="browser-run-target"
          data-testid="browser-run-target"
          style={{
            left: percent(target[0], size.width),
            top: percent(target[1], size.height),
            width: percent(target[2], size.width),
            height: percent(target[3], size.height)
          }}
        />
      )}
      {!!step.top.length && (
        <ol className="browser-run-likely" aria-label="Likeliest actions">
          {step.top.map((item, index) => (
            <li key={index}>
              <span className="truncate">{item.label}</span>
              <span>{Math.round(item.probability * PERCENT)}%</span>
            </li>
          ))}
        </ol>
      )}
    </div>
  )
}
