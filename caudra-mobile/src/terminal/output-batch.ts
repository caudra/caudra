/** Runs `run` once, later, and answers how to cancel it. */
export type Schedule = (run: () => void) => () => void

interface Queued {
  output: Uint8Array
  drawn: () => void
}

/**
 * Gathers the output a link hands its screen until the next `schedule` runs into one numbered
 * write, so a burst crosses the bridge to the WebView once. The screen's answer that it drew a
 * write runs the callbacks of every output in it, in the order the link handed them.
 */
export class OutputBatches {
  private written = 0
  private queued: Queued[] = []
  private cancel: (() => void) | null = null
  private readonly pending = new Map<number, (() => void)[]>()
  private readonly schedule: Schedule
  private readonly send: (write: number, output: Uint8Array) => void

  constructor(schedule: Schedule, send: (write: number, output: Uint8Array) => void) {
    this.schedule = schedule
    this.send = send
  }

  write(output: Uint8Array, drawn: () => void) {
    this.queued.push({ output, drawn })
    this.cancel ??= this.schedule(() => this.flush())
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

  private flush() {
    this.cancel = null
    const batch = this.queued
    this.queued = []
    const output = new Uint8Array(batch.reduce((length, queued) => length + queued.output.length, 0))
    let offset = 0
    for (const queued of batch) {
      output.set(queued.output, offset)
      offset += queued.output.length
    }
    const write = ++this.written
    this.pending.set(write, batch.map((queued) => queued.drawn))
    this.send(write, output)
  }
}
