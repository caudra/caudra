import { useEffect, useRef, useState } from "react"
import { ZodError } from "zod"

import type { Accounts } from "@/accounts/api"
import { featureNotice } from "@/connection/compatibility"
import { Refused } from "@/lib/api"
import { errorMessage } from "@/lib/error-message"
import { useApp } from "@/store"

const POLL_MS = 60_000
const INITIAL = { data: null as Accounts | null, error: null as string | null, busy: true }

export function useAccounts() {
  const client = useApp(state => state.accountsClient)
  const [result, setResult] = useState(INITIAL)
  const refresh = useRef<() => void>(() => {})
  useEffect(() => {
    let mounted = true
    let pending = false
    async function load(requestReading: boolean) {
      if (pending) return
      pending = true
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
    refresh.current = () => void load(true)
    void load(false)
    const timer = setInterval(() => void load(false), POLL_MS)
    return () => { mounted = false; clearInterval(timer) }
  }, [client])
  return { ...result, refresh: () => refresh.current() }
}
