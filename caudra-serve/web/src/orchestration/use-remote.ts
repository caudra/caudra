import { useEffect, useRef, useState } from "react"
import { coalescedRead } from "./refresh"

export function useRemote<T>(load: () => Promise<T>, revision: number | string) {
  const [result, setResult] = useState<{
    source: typeof load
    data: T | null
    error: string | null
  } | null>(null)
  const queue = useRef<ReturnType<typeof coalescedRead<T>> | null>(null)
  useEffect(() => {
    const current = coalescedRead(load, (data, error) =>
      setResult((previous) => ({
        source: load,
        data: data ?? (previous?.source === load ? previous.data : null),
        error
      }))
    )
    queue.current = current
    return () => {
      current.dispose()
      queue.current = null
    }
  }, [load])
  useEffect(() => {
    void queue.current?.refresh()
  }, [load, revision])
  return {
    data: result?.source === load ? result.data : null,
    error: result?.source === load ? result.error : null,
    refresh: () => {
      void queue.current?.refresh()
    }
  }
}
