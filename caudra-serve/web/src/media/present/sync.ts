import { MAX_SLIDE_NUMBER, MAX_STEP } from "@/drawing/slide-limits"
import { isStroke, MAX_PAGE_STROKES, type Stroke } from "./ink"
import type { Command } from "./keys"
import { isTimerState, type TimerState } from "./timer"

const CHANNEL_PREFIX = "caudra-present:"
/** The longest presenter id a window takes from another. */
const MAX_ID_LENGTH = 64
/** The longest frame id a window takes from another. */
const MAX_FRAME_ID_LENGTH = 256
/** The commands an audience window passes to the presenter: what a clicker or keyboard at the
 * audience's screen sends to move the talk. */
export const FORWARDED: ReadonlySet<Command> = new Set<Command>(["next-step", "previous-step", "next-slide", "previous-slide", "first", "last", "black", "white"])
const BLANKS = ["black", "white"] as const

export type Blank = (typeof BLANKS)[number]

/** A point on the slide, as shares of its width and height from its top left corner. */
export interface SlidePoint {
  x: number
  y: number
}

/** What the presenter shows the audience. `presenter` names the presenter's page, whose `revision`
 * counts its states, so an audience takes only a newer state from it, and any state from a new one. */
export interface PresentState {
  presenter: string
  revision: number
  slide: { id: string; index: number }
  step: number
  blank: Blank | null
  timer: TimerState
  /** Where the presenter's laser points, null while it points nowhere. */
  cursor: SlidePoint | null
}

/** Where ink the presenter sends belongs: the slide of the frame `slide`, from the presenter's page
 * `presenter`, numbered by `revision` as its states are. */
interface InkPlace {
  presenter: string
  revision: number
  slide: string
}

/** The strokes over a slide. */
export interface PageInk extends InkPlace {
  strokes: readonly Stroke[]
}

/** The stroke the presenter draws over a slide, or null once it went without being added. */
export interface LiveInk extends InkPlace {
  stroke: Stroke | null
}

export type SyncMessage =
  | { type: "state"; state: PresentState }
  | { type: "hello" }
  | { type: "command"; command: Command; presenter: string }
  | { type: "ink"; ink: PageInk }
  | { type: "live"; live: LiveInk }
  | { type: "end"; presenter: string; left: boolean }

/** What an audience hears besides the presenter's state: ink, the stroke being drawn, and the end of
 * the talk, `left` when the presenter left it rather than the presenter's page going away. */
export interface AudienceListeners {
  ink?: (ink: PageInk) => void
  live?: (live: LiveInk) => void
  end?: (left: boolean) => void
}

/** The part of a `BroadcastChannel` the sync uses. */
export interface Port {
  postMessage(message: SyncMessage): void
  addEventListener(type: "message", listener: (event: MessageEvent) => void): void
  removeEventListener(type: "message", listener: (event: MessageEvent) => void): void
}

/** The point of a picture laid out over `bounds` at the client point `x`, `y`, or null outside it. */
export function slidePoint(bounds: Pick<DOMRect, "left" | "top" | "width" | "height">, x: number, y: number): SlidePoint | null {
  if (bounds.width <= 0 || bounds.height <= 0) return null
  const point = { x: (x - bounds.left) / bounds.width, y: (y - bounds.top) / bounds.height }
  return share(point.x) && share(point.y) ? point : null
}

/** The channel the windows of the talk `talk` about the deck `deck` share. */
export function channelName(deck: string, talk: string): string {
  return `${CHANNEL_PREFIX}${talk}:${deck}`
}

/** `data` as a sync message, or null when it is not one. */
export function parseMessage(data: unknown): SyncMessage | null {
  if (!isRecord(data)) return null
  if (data.type === "hello") return { type: "hello" }
  if (data.type === "command") return FORWARDED.has(data.command as Command) && isId(data.presenter) ? { type: "command", command: data.command as Command, presenter: data.presenter } : null
  if (data.type === "ink") return isPageInk(data.ink) ? { type: "ink", ink: data.ink } : null
  if (data.type === "live") return isLiveInk(data.live) ? { type: "live", live: data.live } : null
  if (data.type === "end") return isId(data.presenter) && typeof data.left === "boolean" ? { type: "end", presenter: data.presenter, left: data.left } : null
  return data.type === "state" && isState(data.state) ? { type: "state", state: data.state } : null
}

/** Whether an audience that last took `last` takes `state`. */
export function newer(last: Pick<PresentState, "presenter" | "revision"> | null, state: Pick<PresentState, "presenter" | "revision">): boolean {
  return last === null || last.presenter !== state.presenter || state.revision > last.revision
}

/** The presenter's end of the sync: `publish` sends each state, `publishInk` the ink over the slide
 * shown, and `publishLive` the stroke being drawn, all numbered, and an audience that says hello
 * hears the latest state and ink. `command` hears what an audience window forwards to this presenter,
 * `rival` whether another presenter's page runs the same talk, and `end` tells the audience the talk
 * ended, `left` when the presenter left it. */
export function presenterSync(port: Port, presenter: string, command: (command: Command) => void, rival: (present: boolean) => void = () => {}) {
  let revision = 0
  let latest: PresentState | null = null
  let latestInk: PageInk | null = null
  const listener = (event: MessageEvent) => {
    const message = parseMessage(event.data)
    if (message?.type === "hello") {
      if (latest) port.postMessage({ type: "state", state: latest })
      if (latestInk) port.postMessage({ type: "ink", ink: latestInk })
    } else if (message?.type === "command" && message.presenter === presenter) command(message.command)
    else if (message?.type === "state" && message.state.presenter !== presenter) rival(true)
    else if (message?.type === "end" && message.presenter !== presenter) rival(false)
  }
  port.addEventListener("message", listener)
  return {
    publish(state: Omit<PresentState, "presenter" | "revision">) {
      latest = { ...state, presenter, revision: ++revision }
      port.postMessage({ type: "state", state: latest })
    },
    publishInk(ink: Omit<PageInk, "presenter" | "revision">) {
      latestInk = { ...ink, presenter, revision: ++revision }
      port.postMessage({ type: "ink", ink: latestInk })
    },
    publishLive: (live: Omit<LiveInk, "presenter" | "revision">) => port.postMessage({ type: "live", live: { ...live, presenter, revision: ++revision } }),
    end: (left: boolean) => port.postMessage({ type: "end", presenter, left }),
    close: () => port.removeEventListener("message", listener),
  }
}

/** The audience's end of the sync: it says hello and follows the first presenter it hears until that
 * presenter ends the talk, leaving any other presenter of the talk alone. It hears each state newer
 * than the last of its kind through `follow`, and ink, strokes, and the end through `listeners`, and
 * forwards commands to that presenter, never a state of its own. Ink of a slide newer than the stroke
 * drawn over it ends that stroke, as the stroke was added, so undo never brings it back. */
export function audienceSync(port: Port, follow: (state: PresentState) => void, listeners: AudienceListeners = {}) {
  let pinned: string | null = null
  let last: PresentState | null = null
  let lastInk: PageInk | null = null
  let lastLive: LiveInk | null = null
  const heard = (presenter: string) => {
    pinned ??= presenter
    return pinned === presenter
  }
  const listener = (event: MessageEvent) => {
    const message = parseMessage(event.data)
    if (message?.type === "state" && heard(message.state.presenter) && newer(last, message.state)) {
      last = message.state
      follow(message.state)
    } else if (message?.type === "ink" && heard(message.ink.presenter) && newer(lastInk, message.ink)) {
      lastInk = message.ink
      listeners.ink?.(message.ink)
      const { presenter, revision, slide } = message.ink
      if (lastLive?.stroke && lastLive.slide === slide && newer(lastLive, message.ink)) {
        lastLive = { presenter, revision, slide, stroke: null }
        listeners.live?.(lastLive)
      }
    } else if (message?.type === "live" && heard(message.live.presenter) && newer(lastLive, message.live)) {
      lastLive = message.live
      listeners.live?.(message.live)
    } else if (message?.type === "end" && message.presenter === pinned) {
      pinned = last = lastInk = lastLive = null
      listeners.end?.(message.left)
    }
  }
  port.addEventListener("message", listener)
  port.postMessage({ type: "hello" })
  return {
    command: (command: Command) => {
      if (pinned !== null) port.postMessage({ type: "command", command, presenter: pinned })
    },
    close: () => port.removeEventListener("message", listener),
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null
}

function isState(value: unknown): value is PresentState {
  if (!isRecord(value) || !isRecord(value.slide)) return false
  const { presenter, revision, slide, step, blank, timer, cursor } = value
  return (
    isId(presenter) &&
    whole(revision) &&
    isFrameId(slide.id) &&
    whole(slide.index) &&
    slide.index < MAX_SLIDE_NUMBER &&
    whole(step) &&
    step <= MAX_STEP &&
    (blank === null || BLANKS.some((known) => known === blank)) &&
    isTimerState(timer) &&
    (cursor === null || (isRecord(cursor) && share(cursor.x) && share(cursor.y)))
  )
}

function isInkPlace(value: unknown): value is InkPlace & Record<string, unknown> {
  return isRecord(value) && isId(value.presenter) && whole(value.revision) && isFrameId(value.slide)
}

function isPageInk(value: unknown): value is PageInk {
  return isInkPlace(value) && Array.isArray(value.strokes) && value.strokes.length <= MAX_PAGE_STROKES && value.strokes.every(isStroke)
}

function isLiveInk(value: unknown): value is LiveInk {
  return isInkPlace(value) && (value.stroke === null || isStroke(value.stroke))
}

function whole(value: unknown): value is number {
  return Number.isSafeInteger(value) && (value as number) >= 0
}

function isId(value: unknown): value is string {
  return typeof value === "string" && value.length <= MAX_ID_LENGTH
}

function isFrameId(value: unknown): value is string {
  return typeof value === "string" && value.length <= MAX_FRAME_ID_LENGTH
}

function share(value: unknown): value is number {
  return typeof value === "number" && value >= 0 && value <= 1
}
