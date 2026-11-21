/** Runs a callback every so often; the function it returns stops it. */
export type Ticker = (run: () => void) => () => void

const SWEEP_MS = 10_000

const interval: Ticker = run => {
  const timer = setInterval(run, SWEEP_MS)
  return () => clearInterval(timer)
}

type Parked = { host: Element; destroy: () => void }

/** Editors kept while `<Activity>` hides the component that holds them, so showing it again
 * reuses them rather than building them anew. React never tells a hidden component that it
 * unmounted, so every so often those whose host left the document are destroyed. */
export class Parking {
  private readonly parked = new Set<Parked>()
  private readonly ticker: Ticker
  private stop: (() => void) | null = null

  constructor(ticker: Ticker = interval) {
    this.ticker = ticker
  }

  /** Keeps what `destroy` frees while `host` stays in the document. The returned function
   * takes it back, leaving it to its owner again. */
  park(host: Element, destroy: () => void): () => void {
    const parked = { host, destroy }
    this.parked.add(parked)
    this.stop ??= this.ticker(() => this.sweep())
    return () => {
      this.parked.delete(parked)
      this.idle()
    }
  }

  private sweep() {
    for (const parked of this.parked) {
      if (parked.host.isConnected) continue
      this.parked.delete(parked)
      parked.destroy()
    }
    this.idle()
  }

  private idle() {
    if (this.parked.size > 0) return
    this.stop?.()
    this.stop = null
  }
}

export const PARKED_EDITORS = new Parking()
