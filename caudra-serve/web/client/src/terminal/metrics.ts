import { CONTROL_TAG, FRAME_PART_TAG, FRAME_TAG, OUTPUT_TAG } from "@/terminal/link"

/** The window property the terminals' metrics are read from. */
export const TERMINAL_METRICS_GLOBAL = "__caudraTerminalMetrics"
/** The most typed inputs waiting for their echo, and the most samples, a
 * terminal keeps. */
export const METRICS_KEPT = 1000
const MS_PER_SECOND = 1000

/** What a terminal's sockets carried from the server, in bytes. */
export interface Carried {
  output: number
  frames: number
  control: number
}

export interface MetricsSnapshot {
  /** From each typed input to the screen drawing its echo, oldest first. */
  keystrokeToPaintMs: number[]
  bytes: Carried
  /** Since the first byte came. */
  seconds: number
  /** Output and frame bytes, the screen's own traffic, per second. */
  screenBytesPerSecond: number
}

export interface TerminalMetricsView {
  snapshot: () => Record<string, MetricsSnapshot>
}

function kept<T>(list: T[], item: T) {
  list.push(item)
  if (list.length > METRICS_KEPT) list.shift()
}

/** One terminal's keystroke-to-paint times and the bytes its sockets
 * carried, for tests and DevTools. */
export class TerminalMetrics {
  private typedAt: { seq: number; at: number }[] = []
  private samples: number[] = []
  private bytes: Carried = { output: 0, frames: 0, control: 0 }
  private firstAt: number | null = null

  /** The page sent input `seq` at `now`. */
  typed(seq: number, now: number) {
    kept(this.typedAt, { seq, at: now })
  }

  /** The screen drew the echo of every input up to `seq` at `now`. */
  echoed(seq: number, now: number) {
    while (this.typedAt.length > 0 && this.typedAt[0].seq <= seq) {
      kept(this.samples, now - this.typedAt.shift()!.at)
    }
  }

  /** A message of `length` bytes tagged `tag` came at `now`. */
  received(tag: number, length: number, now: number) {
    this.firstAt ??= now
    if (tag === OUTPUT_TAG) this.bytes.output += length
    else if (tag === FRAME_TAG || tag === FRAME_PART_TAG) this.bytes.frames += length
    else if (tag === CONTROL_TAG) this.bytes.control += length
  }

  snapshot(now: number): MetricsSnapshot {
    const seconds = this.firstAt === null ? 0 : (now - this.firstAt) / MS_PER_SECOND
    const screen = this.bytes.output + this.bytes.frames
    return {
      keystrokeToPaintMs: [...this.samples],
      bytes: { ...this.bytes },
      seconds,
      screenBytesPerSecond: seconds > 0 ? screen / seconds : 0,
    }
  }
}

/** Lets tests and DevTools read `metrics`, by terminal, from `host`. */
export function exposeTerminalMetrics(host: object, metrics: Map<string, TerminalMetrics>, now: () => number) {
  const view: TerminalMetricsView = {
    snapshot: () => Object.fromEntries([...metrics].map(([key, terminal]) => [key, terminal.snapshot(now())])),
  }
  Object.defineProperty(host, TERMINAL_METRICS_GLOBAL, { value: view, configurable: true })
}
