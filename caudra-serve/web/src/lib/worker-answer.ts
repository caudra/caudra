/** What `worker` answers `request`, a reply holding `error` thrown as one, with the worker ended
 * once it answers, `signal` aborts, or `deadlineMs` passes, which throws `late`. */
export async function workerAnswer<Answer extends object>(worker: Worker, request: unknown, signal: AbortSignal, deadlineMs: number, late: string, failed: string): Promise<Answer> {
  let deadline: ReturnType<typeof setTimeout> | undefined
  try {
    return await new Promise<Answer>((resolve, reject) => {
      signal.throwIfAborted()
      signal.addEventListener("abort", () => reject(signal.reason), { once: true })
      deadline = setTimeout(() => reject(new Error(late)), deadlineMs)
      worker.onmessage = ({ data }: MessageEvent<Answer | { error: string }>) => "error" in data ? reject(new Error(data.error)) : resolve(data)
      worker.onerror = event => reject(new Error(event.message || failed))
      worker.postMessage(request)
    })
  } finally {
    clearTimeout(deadline)
    worker.terminate()
  }
}
