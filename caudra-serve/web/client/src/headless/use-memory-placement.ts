import { useEffect, useRef, useState } from "react"

import { memoryRefusal, refusedField } from "@/headless/use-memory-collections"
import { Refused } from "@/lib/api"
import type { MemoryOwner, PlacementStatus } from "@/memory/api"
import { ambiguous, startReview } from "@/memory/placement"
import { PLACEMENT_STALE } from "@/memory/text"
import { useApp } from "@/store"

export const PLACEMENT_POLL_MS = 4000
const NOT_FOUND = 404
const PROJECT_FIELD = "project"

/** Collection `id`'s note placement review: read, polled while it waits or runs, and started on demand at the
 * collection's revision. `reload` reads the collection again after a start found it changed, and after a review it
 * followed finished, which moved notes. */
export function useMemoryPlacement(owner: MemoryOwner, id: string, revision: number | null, reload: () => void) {
  const client = useApp((state) => state.memoryClient)
  const [checkout, setCheckout] = useState<string | null>(null)
  const [job, setJob] = useState<number | null>(null)
  const [busy, setBusy] = useState(false)
  const [status, setStatus] = useState<PlacementStatus | null>(null)
  const [choosing, setChoosing] = useState(false)
  const [failure, setFailure] = useState<string | null>(null)
  const [starting, setStarting] = useState(false)
  const [tick, setTick] = useState(0)
  const review = status?.review ?? null
  const active = review?.status === "queued" || review?.status === "running"
  const followed = useRef<number | null>(null)
  const inFlight = useRef(false)
  const queued = useRef<number | null>(null)

  /** The checkout lost sight of the collection: drop it and read again, so the picker offers those that see it. */
  const lostCheckout = () => {
    setCheckout(null)
    setJob(null)
    setBusy(false)
    setChoosing(true)
    setTick((current) => current + 1)
  }

  useEffect(() => {
    const abort = new AbortController()
    client.placement(owner, id, checkout, abort.signal, job ?? undefined).then(
      (read) => {
        if (abort.signal.aborted) return
        setStatus(read)
        setFailure(null)
      },
      (error: unknown) => {
        if (abort.signal.aborted) return
        if (checkout !== null && refusedField(error) === PROJECT_FIELD) return lostCheckout()
        if (job === null || !(error instanceof Refused) || error.status !== NOT_FOUND) return setFailure(memoryRefusal(error))
        setJob(null)
        setBusy(false)
      },
    )
    return () => abort.abort()
  }, [client, owner, id, checkout, job, tick])

  useEffect(() => {
    if (!active) return
    const timer = setTimeout(() => setTick((current) => current + 1), PLACEMENT_POLL_MS)
    return () => clearTimeout(timer)
  }, [active, status])

  useEffect(() => {
    if (review === null) return
    if (active) followed.current = review.id
    else if (review.id === followed.current) {
      followed.current = null
      if (review.status === "completed") reload()
    }
  }, [active, review, reload])

  /** Starts a review at `at`. A start asked for while another is on its way waits for it, and only the newest revision
   * asked for runs then. */
  const start = async (at = revision) => {
    if (at === null) return
    if (inFlight.current) {
      queued.current = Math.max(at, queued.current ?? at)
      return
    }
    inFlight.current = true
    setStarting(true)
    setFailure(null)
    try {
      const started = await startReview(client, owner, id, at, checkout, reload)
      setStatus(started.status ?? status)
      setChoosing(started.kind !== "running")
      if (started.kind !== "running") return
      setCheckout(started.checkout)
      setJob(started.job)
      setBusy(started.busy)
    } catch (error) {
      if (refusedField(error) === PROJECT_FIELD) lostCheckout()
      else setFailure(memoryRefusal(error, PLACEMENT_STALE))
    } finally {
      inFlight.current = false
      setStarting(false)
    }
  }

  useEffect(() => {
    const at = queued.current
    if (starting || at === null) return
    queued.current = null
    void start(at)
  }, [starting])

  return {
    status,
    review,
    active,
    busy,
    /** Whether the strip asks for a checkout, or says none sees the collection: after a start found no default, or
     * before any review when several see it. */
    choosing: status !== null && (choosing || (review === null && ambiguous(status))),
    failure,
    starting,
    checkout: checkout ?? status?.project ?? null,
    /** Picks the checkout to read and review, dropping the review followed before. */
    choose: (picked: string) => {
      setChoosing(true)
      setCheckout(picked)
      setJob(null)
      setBusy(false)
    },
    start,
    reload: () => setTick((current) => current + 1),
  }
}

export type MemoryPlacement = ReturnType<typeof useMemoryPlacement>
