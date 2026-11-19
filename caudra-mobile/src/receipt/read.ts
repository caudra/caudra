import { useEffect, useState } from "react"
import { errorMessage } from "@/lib/error-message"

export function useRead<T>(load: () => Promise<T>) {
  const [result, setResult] = useState<{ load: typeof load; value?: T; error?: string }>()
  useEffect(() => {
    let current = true
    load().then(value => current && setResult({ load, value }), error => current && setResult({ load, error: errorMessage(error) }))
    return () => { current = false }
  }, [load])
  return result?.load === load ? result : undefined
}
