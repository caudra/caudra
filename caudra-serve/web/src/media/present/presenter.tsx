import { Component, useEffect, useRef, useState, type PointerEvent, type ReactNode } from "react"
import { AArrowDownIcon, AArrowUpIcon, PauseIcon, PencilIcon, PlayIcon, RotateCcwIcon } from "lucide-react"
import { toast } from "sonner"

import { Markdown } from "#web/chat/markdown"
import { Textarea } from "#web/components/ui/textarea"
import type { Fields } from "@/drawing/restore"
import type { Slide } from "@/drawing/slides"
import { mediaError } from "../client"
import type { PictureOptions } from "../drawing-render"
import {
  audienceBlank,
  CANCEL_NOTES,
  COUNTDOWN_MINUTES,
  EDIT_NOTES,
  END_OF_DECK,
  LARGER_NOTES,
  NO_NOTES,
  NOTES,
  NOTES_NOT_SAVED,
  notesTooLong,
  PACE,
  PAUSE_TIMER,
  RESET_TIMER,
  SAVE_NOTES,
  SAVING_NOTES,
  slidePosition,
  SMALLER_NOTES,
  START_TIMER,
  STEP_SCRUBBER,
  stepMarker,
  stepPosition,
  UP_NEXT,
  WALL_CLOCK,
} from "../drawing-words"
import { LaserDot, SHOWN_PICTURE } from "./laser"
import type { Position } from "./navigation"
import { MAX_NOTES_BYTES, NOTES_FONT_KEY, notesFit, notesFontStep, noteSegments, segmentState, storedNotesFont, type SegmentState } from "./notes"
import { SlideImage } from "./picture"
import { slidePoint, type Blank, type SlidePoint } from "./sync"
import { clockText, elapsed, paceOf, paused, reset, running, started, type Pace, type TimerState } from "./timer"
import { reducedMotion } from "./transition"

const TICK_MS = 1_000
const MINUTE_MS = 60_000
/** The longest countdown the presenter sets, in minutes. */
const MAX_MINUTES = 600
const ACTION = "media-action text-white"
const SEGMENT_STYLE: Record<SegmentState, string> = {
  past: "opacity-50",
  current: "rounded bg-white/10 ring-1 ring-white/40",
  future: "",
}
const PACE_STYLE: Record<Pace, string> = { on: "bg-green-500", behind: "bg-amber-500", late: "bg-red-500" }
const CLOCK: Intl.DateTimeFormatOptions = { hour: "2-digit", minute: "2-digit" }

/** The presenter's view of a talk: the slide at `at` with the laser the presenter points through
 * `point` and the `ink` layer over it, what comes next, the slide's notes with the part for the step
 * shown marked, the timer, the time of day, and a scrubber over the slide's steps. With `saveNotes`
 * the notes edit in place. */
export function Presenter({
  hash,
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
  hash: string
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
  saveNotes?: (frame: string, notes: string) => Promise<void>
}) {
  const slide = slides[at.slide]!
  const steps = stepsAt(at.slide)
  const pictureStep = ({ slide, step }: Position) => (step < stepsAt(slide) ? step : undefined)
  const next = at.step < steps ? { slide: at.slide, step: at.step + 1 } : at.slide < slides.length - 1 ? { slide: at.slide + 1, step: 0 } : null
  const pointing = useRef(false)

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
            <SlideImage hash={hash} file={file} slide={slide} options={{ ...options, step: pictureStep(at) }} alt={title} />
            {ink}
            <LaserDot cursor={cursor} />
          </div>
          <div className="flex min-h-0 flex-1 flex-col items-center gap-1">
            <span className="text-xs opacity-70">{UP_NEXT}</span>
            {next ? (
              <SlideImage hash={hash} file={file} slide={slides[next.slide]!} options={{ ...options, step: pictureStep(next) }} alt="" testId="next-slide-picture" className="min-h-0 max-w-full flex-1 object-contain" />
            ) : (
              <p className="text-sm" data-testid="end-of-deck">
                {END_OF_DECK}
              </p>
            )}
          </div>
        </div>
        <SlideNotes key={slide.id} slide={slide} step={at.step} steps={steps} jump={(step) => go({ slide: at.slide, step })} save={saveNotes} />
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

/** The notes of `slide`, a part for each step, which marks the part for the step shown and jumps to
 * a part's step on a double click or its chip. With `save` an Edit button turns them into text to
 * change, which Escape leaves as they were. */
function SlideNotes({ slide, step, steps, jump, save }: { slide: Slide; step: number; steps: number; jump: (step: number) => void; save?: (frame: string, notes: string) => Promise<void> }) {
  const notes = slide.notes ?? ""
  const segments = noteSegments(notes)
  const shown = Math.min(step, segments.length - 1)
  const [size, setSize] = useState(() => storedNotesFont(localStorage))
  const [draft, setDraft] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const current = useRef<HTMLDivElement>(null)
  useEffect(() => {
    current.current?.scrollIntoView({ block: "nearest", behavior: reducedMotion() ? "auto" : "smooth" })
  }, [shown, draft === null])

  const resize = (by: 1 | -1) => {
    const next = notesFontStep(size, by)
    setSize(next)
    try {
      localStorage.setItem(NOTES_FONT_KEY, String(next))
    } catch {
      // Private browsing and full storage only lose the size the next Present starts at.
    }
  }
  const store = (frame: string, text: string) => {
    if (!save) return
    setSaving(true)
    save(frame, text)
      .then(() => setDraft(null))
      .catch((error: unknown) => toast.error(NOTES_NOT_SAVED, { description: mediaError(error) }))
      .finally(() => setSaving(false))
  }
  const fits = draft === null || notesFit(draft)

  return (
    <section aria-label={NOTES} className="flex min-h-0 flex-[2] flex-col gap-1 md:max-w-[40%]" data-testid="slide-notes">
      <div className="flex shrink-0 items-center gap-1">
        <span className="flex-1 text-xs opacity-70">{NOTES}</span>
        <button type="button" className={ACTION} onClick={() => resize(-1)} aria-label={SMALLER_NOTES} title={SMALLER_NOTES}>
          <AArrowDownIcon className="size-4" />
        </button>
        <button type="button" className={ACTION} onClick={() => resize(1)} aria-label={LARGER_NOTES} title={LARGER_NOTES}>
          <AArrowUpIcon className="size-4" />
        </button>
        {save && draft === null && (
          <button type="button" className={ACTION} onClick={() => setDraft(notes)}>
            <PencilIcon className="size-4" />
            {EDIT_NOTES}
          </button>
        )}
        {draft !== null && (
          <>
            <button type="button" className={ACTION} disabled={saving} onClick={() => setDraft(null)}>
              {CANCEL_NOTES}
            </button>
            <button type="button" className={ACTION} disabled={saving || !fits} onClick={() => store(slide.id, draft)}>
              {saving ? SAVING_NOTES : SAVE_NOTES}
            </button>
          </>
        )}
      </div>
      {!fits && (
        <p className="text-xs text-red-400" role="alert">
          {notesTooLong(MAX_NOTES_BYTES)}
        </p>
      )}
      {draft !== null ? (
        <Textarea
          aria-label={NOTES}
          className="min-h-0 flex-1 resize-none border-white/30 p-2 font-mono select-text field-sizing-fixed dark:bg-transparent"
          style={{ fontSize: size }}
          value={draft}
          autoFocus
          readOnly={saving}
          onChange={(event) => setDraft(event.target.value)}
          onKeyDown={(event) => {
            if (event.key !== "Escape" || saving) return
            event.preventDefault()
            setDraft(null)
          }}
        />
      ) : (
        <div className="min-h-0 flex-1 overflow-y-auto pr-1 select-text" style={{ fontSize: size }}>
          {notes.trim() === "" ? (
            <p className="opacity-70">{NO_NOTES}</p>
          ) : (
            segments.map((text, index) => (
              <div
                key={index}
                ref={index === shown ? current : undefined}
                className={`p-1 motion-safe:transition-opacity ${SEGMENT_STYLE[segmentState(index, shown)]}`}
                data-testid="notes-segment"
                data-state={segmentState(index, shown)}
                onDoubleClick={() => jump(Math.min(index, steps))}
              >
                {index > 0 && (
                  <button type="button" className="rounded-full border border-white/40 px-2 text-xs" onClick={() => jump(Math.min(index, steps))}>
                    {stepMarker(index)}
                  </button>
                )}
                {text.trim() !== "" && (
                  <PlainOnFailure text={text}>
                    <Markdown text={text} />
                  </PlainOnFailure>
                )}
              </div>
            ))
          )}
        </div>
      )}
    </section>
  )
}

/** Shows `text` as it is when the Markdown of it fails to render. */
class PlainOnFailure extends Component<{ text: string; children: ReactNode }, { failed: boolean }> {
  state = { failed: false }

  static getDerivedStateFromError() {
    return { failed: true }
  }

  render() {
    return this.state.failed ? <p className="whitespace-pre-wrap">{this.props.text}</p> : this.props.children
  }
}
