import { useEffect, useRef, useState } from "react"
import { ZodError } from "zod"

import type { Accounts } from "@/accounts/api"
import { featureNotice } from "@/connection/compatibility"
import { Refused } from "@/lib/api"
import { errorMessage } from "@/lib/error-message"
import { useApp } from "@/store"

const POLL_MS = 60_000
const INITIAL = { data: null as Accounts | null, error: null as string | null, busy: true }

interface Loader {
  load: (requestReading: boolean) => Promise<void>
  /** When the last load started, null before the first. */
  startedAt: () => number | null
}

const IDLE: Loader = { load: async () => {}, startedAt: () => null }

/**
 * The server's account usage, polled while `active`. A caller that pauses, as a screen out of focus or an app in the
 * background does, polls again when it resumes, at once if the last load is a poll interval old.
 */
export function useAccounts(active = true) {
  const client = useApp(state => state.accountsClient)
  const [result, setResult] = useState(INITIAL)
  const loader = useRef(IDLE)
  useEffect(() => {
    let mounted = true
    let pending = false
    let startedAt: number | null = null
    async function load(requestReading: boolean) {
      if (pending) return
      pending = true
      startedAt = Date.now()
      setResult(previous => ({ ...previous, busy: true }))
      try {
        if (requestReading) await client.refresh()
        if (!mounted) return
        const data = await client.list()
        if (mounted) setResult({ data, error: null, busy: false })
      } catch (cause) {
        const error = cause instanceof Refused && cause.status === 404 ? featureNotice("account usage")
          : cause instanceof ZodError || cause instanceof SyntaxError ? "The server returned unreadable account data."
          : `Could not load account usage: ${errorMessage(cause)}`
        if (mounted) setResult(previous => ({ ...previous, error, busy: false }))
      } finally {
        pending = false
      }
    }
    setResult(INITIAL)
    loader.current = { load, startedAt: () => startedAt }
    return () => { mounted = false; loader.current = IDLE }
  }, [client])
  useEffect(() => {
    if (!active) return
    const { load, startedAt } = loader.current
    const last = startedAt()
    const wait = last === null ? 0 : Math.max(0, last + POLL_MS - Date.now())
    if (wait === 0) void load(false)
    let timer = setTimeout(function poll() {
      void load(false)
      timer = setTimeout(poll, POLL_MS)
    }, wait === 0 ? POLL_MS : wait)
    return () => clearTimeout(timer)
  }, [client, active])
  return { ...result, refresh: () => void loader.current.load(true) }
}
