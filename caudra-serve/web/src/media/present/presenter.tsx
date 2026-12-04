import { useEffect, useRef, useState, type PointerEvent, type ReactNode } from "react"
import { PauseIcon, PlayIcon, RotateCcwIcon } from "lucide-react"

import type { Fields } from "@/drawing/restore"
import type { Slide } from "@/drawing/slides"
import type { PictureOptions } from "../drawing-render"
import { audienceBlank, COUNTDOWN_MINUTES, END_OF_DECK, PACE, PAUSE_TIMER, RESET_TIMER, slidePosition, START_TIMER, STEP_SCRUBBER, stepPosition, UP_NEXT, WALL_CLOCK } from "../drawing-words"
import { LaserDot, SHOWN_PICTURE } from "./laser"
import { following, pictureStep, type Position } from "./navigation"
import { SlideImage } from "./picture"
import { SlideNotes, useNoteDrafts, type SaveNotes } from "./slide-notes"
import { slidePoint, type Blank, type SlidePoint } from "./sync"
import { clockText, elapsed, paceOf, paused, reset, running, started, type Pace, type TimerState } from "./timer"

const TICK_MS = 1_000
const MINUTE_MS = 60_000
/** The longest countdown the presenter sets, in minutes. */
const MAX_MINUTES = 600
const ACTION = "media-action text-white"
const PACE_STYLE: Record<Pace, string> = { on: "bg-green-500", behind: "bg-amber-500", late: "bg-red-500" }
const CLOCK: Intl.DateTimeFormatOptions = { hour: "2-digit", minute: "2-digit" }

/** The presenter's view of a talk: the slide at `at` with the laser the presenter points through
 * `point` and the `ink` layer over it, what comes next, the slide's notes with the part for the step
 * shown marked, the timer, the time of day, and a scrubber over the slide's steps. With `saveNotes`
 * the notes edit in place, and a draft stays with its slide while the talk moves. */
export function Presenter({
  file,
  slides,
  at,
  stepsAt,
  options,
  title,
  go,
  timer,
  setTimer,
  cursor,
  point,
  blank,
  ink,
  saveNotes,
}: {
  file: Fields
  slides: Slide[]
  at: Position
  stepsAt: (slide: number) => number
  options: PictureOptions
  title: string
  go: (to: Position) => void
  timer: TimerState
  setTimer: (timer: TimerState) => void
  cursor: SlidePoint | null
  point: (cursor: SlidePoint | null) => void
  blank: Blank | null
  ink: ReactNode
  saveNotes?: SaveNotes
}) {
  const slide = slides[at.slide]!
  const steps = stepsAt(at.slide)
  const next = following(at, slides.length, stepsAt)
  const pointing = useRef(false)
  const drafts = useNoteDrafts(saveNotes)

  const aim = (event: PointerEvent<HTMLElement>) => {
    const picture = event.currentTarget.querySelector(SHOWN_PICTURE)
    point(picture ? slidePoint(picture.getBoundingClientRect(), event.clientX, event.clientY) : null)
  }
  const stopAiming = () => {
    pointing.current = false
    point(null)
  }

  return (
    <div className="flex min-h-0 flex-1 flex-col" data-testid="presenter">
      <TalkBar at={at} count={slides.length} steps={steps} go={go} timer={timer} setTimer={setTimer} />
      {blank !== null && (
        <p className="shrink-0 px-2 text-center text-sm" role="status">
          {audienceBlank(blank)}
        </p>
      )}
      <div className="flex min-h-0 flex-1 flex-col gap-2 p-2 md:flex-row">
        <div className="flex min-h-0 flex-[3] flex-col gap-2">
          <div
            className="relative flex min-h-0 flex-[3] touch-none items-center justify-center"
            onPointerDown={(event) => {
              event.currentTarget.setPointerCapture(event.pointerId)
              pointing.current = true
              aim(event)
            }}
            onPointerMove={(event) => {
              if (pointing.current) aim(event)
            }}
            onPointerUp={stopAiming}
            onPointerCancel={stopAiming}
          >
            <SlideImage file={file} slide={slide} options={{ ...options, step: pictureStep(at, stepsAt) }} alt={title} />
            {ink}
            <LaserDot cursor={cursor} />
          </div>
          <div className="flex min-h-0 flex-1 flex-col items-center gap-1">
            <span className="text-xs opacity-70">{UP_NEXT}</span>
            {next ? (
              <SlideImage file={file} slide={slides[next.slide]!} options={{ ...options, step: pictureStep(next, stepsAt) }} alt="" testId="next-slide-picture" className="min-h-0 max-w-full flex-1 object-contain" />
            ) : (
              <p className="text-sm" data-testid="end-of-deck">
                {END_OF_DECK}
              </p>
            )}
          </div>
        </div>
        <SlideNotes key={slide.id} slide={slide} step={at.step} steps={steps} jump={(step) => go({ slide: at.slide, step })} drafts={drafts} />
      </div>
    </div>
  )
}

/** The timer, which counts up, or down from the minutes set, with how the talk keeps pace with
 * them; the time of day; where the talk is; and a scrubber over the slide's steps. */
function TalkBar({ at, count, steps, go, timer, setTimer }: { at: Position; count: number; steps: number; go: (to: Position) => void; timer: TimerState; setTimer: (timer: TimerState) => void }) {
  const [now, setNow] = useState(Date.now)
  useEffect(() => {
    const ticks = setInterval(() => setNow(Date.now()), TICK_MS)
    return () => clearInterval(ticks)
  }, [])
  const ran = elapsed(timer, now)
  const { countdownMs } = timer
  const pace = countdownMs !== null && timer.startedAt !== null ? paceOf(ran, countdownMs, at.slide, count) : null
  const going = running(timer)
  return (
    <div className="flex shrink-0 flex-wrap items-center gap-x-3 gap-y-1 px-2 text-sm" data-testid="talk-bar">
      <span className="flex items-center gap-1">
        <span className="font-mono text-lg tabular-nums" data-testid="talk-timer">
          {clockText(countdownMs === null ? ran : countdownMs - ran)}
        </span>
        <button type="button" className={ACTION} onClick={() => setTimer(going ? paused(timer, Date.now()) : started(timer, Date.now()))} aria-label={going ? PAUSE_TIMER : START_TIMER} title={going ? PAUSE_TIMER : START_TIMER}>
          {going ? <PauseIcon className="size-4" /> : <PlayIcon className="size-4" />}
        </button>
        <button type="button" className={ACTION} onClick={() => setTimer(reset(timer))} aria-label={RESET_TIMER} title={RESET_TIMER}>
          <RotateCcwIcon className="size-4" />
        </button>
        <label className="flex items-center gap-1 text-xs opacity-80">
          {COUNTDOWN_MINUTES}
          <input
            type="number"
            min={0}
            max={MAX_MINUTES}
            className="w-14 rounded border border-white/30 bg-transparent px-1"
            value={countdownMs === null ? "" : countdownMs / MINUTE_MS}
            onChange={(event) => {
              const minutes = Math.min(MAX_MINUTES, Number(event.target.value))
              setTimer({ ...timer, countdownMs: minutes > 0 ? minutes * MINUTE_MS : null })
            }}
          />
        </label>
      </span>
      {pace !== null && countdownMs !== null && (
        <span className="flex items-center gap-1" data-testid="talk-pace" data-pace={pace}>
          <span className="h-1.5 w-24 overflow-hidden rounded bg-white/20">
            <span className={`block h-full ${PACE_STYLE[pace]}`} style={{ width: `${Math.min(1, ran / countdownMs) * 100}%` }} />
          </span>
          <span className="text-xs">{PACE[pace]}</span>
        </span>
      )}
      <time className="tabular-nums opacity-80" aria-label={WALL_CLOCK}>
        {new Date(now).toLocaleTimeString([], CLOCK)}
      </time>
      <span data-testid="talk-position">{slidePosition(at.slide, count)}</span>
      {steps > 0 && (
        <label className="flex items-center gap-1 text-xs">
          <input type="range" min={0} max={steps} value={at.step} aria-label={STEP_SCRUBBER} onChange={(event) => go({ slide: at.slide, step: Number(event.target.value) })} />
          {stepPosition(at.step, steps)}
        </label>
      )}
    </div>
  )
}
