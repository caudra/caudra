import type { PlacedMark, ScreenMark } from "@/terminal/link"

/** Runs `run` once, later, and answers how to cancel it. */
export type Schedule = (run: () => void) => () => void

type Queued = ({ output: Uint8Array } | { mark: ScreenMark }) & { drawn: () => void }

function isCount(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0
}

function isMark(value: unknown): value is ScreenMark {
  if (typeof value !== "object" || value === null || !("kind" in value)) return false
  if (value.kind === "live" || value.kind === "answering") return true
  return value.kind === "echoed" && "seq" in value && isCount(value.seq)
}

/** The marks of a write of `length` bytes as the bridge carried them, or none of them for any that
 * is not one a batch sends: each within the output, in order. */
export function marksOf(value: unknown, length: number): PlacedMark[] {
  if (!Array.isArray(value)) return []
  let last = 0
  for (const placed of value as unknown[]) {
    if (typeof placed !== "object" || placed === null || !("at" in placed) || !("mark" in placed)) return []
    const { at, mark } = placed
    if (!isCount(at) || at < last || at > length || !isMark(mark)) return []
    last = at
  }
  return value as PlacedMark[]
}

/**
 * Gathers the output and marks a link hands its screen until the next `schedule` runs into one
 * numbered write, so a burst crosses the bridge to the WebView once. Each mark goes with the byte
 * of the write it came after. The screen's answer that it drew a write runs the callbacks of
 * everything in it, in the order the link handed them.
 */
export class OutputBatches {
  private written = 0
  private queued: Queued[] = []
  private cancel: (() => void) | null = null
  private readonly pending = new Map<number, (() => void)[]>()
  private readonly schedule: Schedule
  private readonly send: (write: number, output: Uint8Array, marks: PlacedMark[]) => void

  constructor(schedule: Schedule, send: (write: number, output: Uint8Array, marks: PlacedMark[]) => void) {
    this.schedule = schedule
    this.send = send
  }

  write(output: Uint8Array, drawn: () => void) {
    this.queue({ output, drawn })
  }

  mark(mark: ScreenMark, drawn: () => void) {
    this.queue({ mark, drawn })
  }

  /** The screen drew write number `write`. */
  drawn(write: number) {
    const callbacks = this.pending.get(write)
    this.pending.delete(write)
    for (const callback of callbacks ?? []) callback()
  }

  /** Drops the output not yet drawn, as its link goes. Numbers carry on, so the screen's late answer
   * for a dropped write runs nothing of the next link's. */
  clear() {
    this.cancel?.()
    this.cancel = null
    this.queued = []
    this.pending.clear()
  }

  private queue(queued: Queued) {
    this.queued.push(queued)
    this.cancel ??= this.schedule(() => this.flush())
  }

  private flush() {
    this.cancel = null
    const batch = this.queued
    this.queued = []
    const output = new Uint8Array(batch.reduce((length, queued) => length + ("output" in queued ? queued.output.length : 0), 0))
    const marks: PlacedMark[] = []
    let offset = 0
    for (const queued of batch) {
      if ("mark" in queued) {
        marks.push({ at: offset, mark: queued.mark })
      } else {
        output.set(queued.output, offset)
        offset += queued.output.length
      }
    }
    const write = ++this.written
    this.pending.set(write, batch.map((queued) => queued.drawn))
    this.send(write, output, marks)
  }
}
