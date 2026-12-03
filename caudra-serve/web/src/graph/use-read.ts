import { useEffect, useState } from "react"

import { errorMessage } from "@/lib/error-message"
import { graphsOff } from "@/graph/client"

export type Read<T> =
  | { kind: "idle" }
  | { kind: "loading"; previous: T | null }
  | { kind: "ready"; data: T }
  | { kind: "failed"; error: string; off: boolean }

const IDLE = { kind: "idle" } as const

/** The answer of `read`, asked again whenever `key` changes and cancelled when it does. A null
 * `key` asks nothing. While a new answer loads, the last one stays for the view to keep showing. */
export function useRead<T>(key: string | null, read: (signal: AbortSignal) => Promise<T>): Read<T> {
  const [state, setState] = useState<{ key: string | null; read: Read<T> }>({ key: null, read: IDLE })
  useEffect(() => {
    if (key === null) return
    const cancel = new AbortController()
    setState(current => ({ key, read: { kind: "loading", previous: current.read.kind === "ready" ? current.read.data : current.read.kind === "loading" ? current.read.previous : null } }))
    read(cancel.signal).then(
      data => { if (!cancel.signal.aborted) setState({ key, read: { kind: "ready", data } }) },
      (error: unknown) => { if (!cancel.signal.aborted) setState({ key, read: { kind: "failed", error: errorMessage(error), off: graphsOff(error) } }) },
    )
    return () => cancel.abort()
  }, [key])
  return key === null ? IDLE : state.read
}

/** What `read` answered last, while a new answer loads too. */
export function shown<T>(read: Read<T>): T | null {
  return read.kind === "ready" ? read.data : read.kind === "loading" ? read.previous : null
}
