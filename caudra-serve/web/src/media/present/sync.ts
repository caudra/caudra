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

export type SyncMessage = { type: "state"; state: PresentState } | { type: "hello" } | { type: "command"; command: Command }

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
  return data.type === "state" && isState(data.state) ? { type: "state", state: data.state } : null
}

/** Whether an audience that last took `last` takes `state`. */
export function newer(last: Pick<PresentState, "presenter" | "revision"> | null, state: PresentState): boolean {
  return last === null || last.presenter !== state.presenter || state.revision > last.revision
}

/** The presenter's end of the sync: `publish` sends each state, numbered, and answers an audience
 * that says hello with the latest; `command` hears what an audience window forwards. */
export function presenterSync(port: Port, presenter: string, command: (command: Command) => void) {
  let revision = 0
  let latest: PresentState | null = null
  const listener = (event: MessageEvent) => {
    const message = parseMessage(event.data)
    if (message?.type === "hello" && latest) port.postMessage({ type: "state", state: latest })
    else if (message?.type === "command") command(message.command)
  }
  port.addEventListener("message", listener)
  return {
    publish(state: Omit<PresentState, "presenter" | "revision">) {
      latest = { ...state, presenter, revision: ++revision }
      port.postMessage({ type: "state", state: latest })
    },
    close: () => port.removeEventListener("message", listener),
  }
}

/** The audience's end of the sync: it says hello, hears each state newer than the last through
 * `follow`, and forwards commands, never a state of its own. */
export function audienceSync(port: Port, follow: (state: PresentState) => void) {
  let last: PresentState | null = null
  const listener = (event: MessageEvent) => {
    const message = parseMessage(event.data)
    if (message?.type !== "state" || !newer(last, message.state)) return
    last = message.state
    follow(message.state)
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

function whole(value: unknown): value is number {
  return typeof value === "number" && Number.isInteger(value) && value >= 0
}

function share(value: unknown): value is number {
  return typeof value === "number" && value >= 0 && value <= 1
}
