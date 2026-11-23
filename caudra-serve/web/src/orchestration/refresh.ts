import { errorMessage } from "@/lib/error-message"

export function coalescedRead<T>(
  load: () => Promise<T>,
  publish: (value: T | null, error: string | null) => void
) {
  let running = false
  let dirty = false
  let disposed = false
  return {
    async refresh() {
      dirty = true
      if (running || disposed) return
      running = true
      while (dirty && !disposed) {
        dirty = false
        try {
          const value = await load()
          if (!disposed) publish(value, null)
        } catch (error) {
          if (!disposed) publish(null, errorMessage(error))
        }
      }
      running = false
    },
    dispose() {
      disposed = true
    }
  }
}
