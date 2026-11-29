/** Tasks that run one at a time in the order they came, so the page answers between them, with at
 * most `maxWaiting` waiting behind the one that runs and the rest refused with `busy`. A task whose
 * signal aborts while it waits leaves the queue at once, settled with the signal's reason, so the
 * bound counts every task the queue still holds. */
export function turns(maxWaiting: number, busy: string) {
  const waiting: (() => Promise<void>)[] = []
  let running = false

  const next = () => {
    if (running) return
    const start = waiting.shift()
    if (!start) return
    running = true
    void start().finally(() => {
      running = false
      next()
    })
  }

  return {
    run<T>(task: () => Promise<T>, signal: AbortSignal): Promise<T> {
      if (signal.aborted) return Promise.reject(signal.reason)
      if (waiting.length >= maxWaiting) return Promise.reject(new Error(busy))
      return new Promise<T>((resolve, reject) => {
        const leave = () => {
          waiting.splice(waiting.indexOf(start), 1)
          reject(signal.reason)
        }
        const start = async () => {
          signal.removeEventListener("abort", leave)
          try {
            resolve(await task())
          } catch (error) {
            reject(error)
          }
        }
        signal.addEventListener("abort", leave, { once: true })
        waiting.push(start)
        next()
      })
    }
  }
}
