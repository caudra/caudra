import { isStroke, MAX_PAGE_STROKES, type Stroke } from "./ink"
import type { Command } from "./keys"
import { isTimerState, type TimerState } from "./timer"

const CHANNEL_PREFIX = "caudra-present:"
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
  | { type: "command"; command: Command }
  | { type: "ink"; ink: PageInk }
  | { type: "live"; live: LiveInk }

/** What an audience hears besides the presenter's state. */
export interface InkListeners {
  ink?: (ink: PageInk) => void
  live?: (live: LiveInk) => void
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

/** The channel the windows presenting the deck `deck` share. */
export function channelName(deck: string): string {
  return CHANNEL_PREFIX + deck
}

/** `data` as a sync message, or null when it is not one. */
export function parseMessage(data: unknown): SyncMessage | null {
  if (!isRecord(data)) return null
  if (data.type === "hello") return { type: "hello" }
  if (data.type === "command") return typeof data.command === "string" && FORWARDED.has(data.command as Command) ? { type: "command", command: data.command as Command } : null
  if (data.type === "ink") return isPageInk(data.ink) ? { type: "ink", ink: data.ink } : null
  if (data.type === "live") return isLiveInk(data.live) ? { type: "live", live: data.live } : null
  return data.type === "state" && isState(data.state) ? { type: "state", state: data.state } : null
}

/** Whether an audience that last took `last` takes `state`. */
export function newer(last: Pick<PresentState, "presenter" | "revision"> | null, state: Pick<PresentState, "presenter" | "revision">): boolean {
  return last === null || last.presenter !== state.presenter || state.revision > last.revision
}

/** The presenter's end of the sync: `publish` sends each state, `publishInk` the ink over the slide
 * shown, and `publishLive` the stroke being drawn, all numbered, and an audience that says hello
 * hears the latest state and ink; `command` hears what an audience window forwards. */
export function presenterSync(port: Port, presenter: string, command: (command: Command) => void) {
  let revision = 0
  let latest: PresentState | null = null
  let latestInk: PageInk | null = null
  const listener = (event: MessageEvent) => {
    const message = parseMessage(event.data)
    if (message?.type === "hello") {
      if (latest) port.postMessage({ type: "state", state: latest })
      if (latestInk) port.postMessage({ type: "ink", ink: latestInk })
    } else if (message?.type === "command") command(message.command)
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
    close: () => port.removeEventListener("message", listener),
  }
}

/** The audience's end of the sync: it says hello, hears each state newer than the last of its kind
 * through `follow`, and each ink and stroke through `listeners`, and forwards commands, never a state
 * of its own. Ink of a slide newer than the stroke drawn over it ends that stroke, as the stroke was
 * added, so undo never brings it back. */
export function audienceSync(port: Port, follow: (state: PresentState) => void, listeners: InkListeners = {}) {
  let last: PresentState | null = null
  let lastInk: PageInk | null = null
  let lastLive: LiveInk | null = null
  const listener = (event: MessageEvent) => {
    const message = parseMessage(event.data)
    if (message?.type === "state" && newer(last, message.state)) {
      last = message.state
      follow(message.state)
    } else if (message?.type === "ink" && newer(lastInk, message.ink)) {
      lastInk = message.ink
      listeners.ink?.(message.ink)
      const { presenter, revision, slide } = message.ink
      if (lastLive?.stroke && lastLive.slide === slide && newer(lastLive, message.ink)) {
        lastLive = { presenter, revision, slide, stroke: null }
        listeners.live?.(lastLive)
      }
    } else if (message?.type === "live" && newer(lastLive, message.live)) {
      lastLive = message.live
      listeners.live?.(message.live)
    }
  }
  port.addEventListener("message", listener)
  port.postMessage({ type: "hello" })
  return {
    command: (command: Command) => port.postMessage({ type: "command", command }),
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
    typeof presenter === "string" &&
    whole(revision) &&
    typeof slide.id === "string" &&
    whole(slide.index) &&
    whole(step) &&
    (blank === null || BLANKS.some((known) => known === blank)) &&
    isTimerState(timer) &&
    (cursor === null || (isRecord(cursor) && share(cursor.x) && share(cursor.y)))
  )
}

function isInkPlace(value: unknown): value is InkPlace & Record<string, unknown> {
  return isRecord(value) && typeof value.presenter === "string" && whole(value.revision) && typeof value.slide === "string"
}

function isPageInk(value: unknown): value is PageInk {
  return isInkPlace(value) && Array.isArray(value.strokes) && value.strokes.length <= MAX_PAGE_STROKES && value.strokes.every(isStroke)
}

function isLiveInk(value: unknown): value is LiveInk {
  return isInkPlace(value) && (value.stroke === null || isStroke(value.stroke))
}

function whole(value: unknown): value is number {
  return typeof value === "number" && Number.isInteger(value) && value >= 0
}

function share(value: unknown): value is number {
  return typeof value === "number" && value >= 0 && value <= 1
}
