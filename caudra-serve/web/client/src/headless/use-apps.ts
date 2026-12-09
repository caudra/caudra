import { useEffect, useRef, useState } from "react"

import { NoApp, RevisionChanged, RollbackConfirmNeeded, type AppDetail, type AppRun, type AppSource, type AppsApi, type Occurrence, type Paged, type RollbackConfirmRequest } from "@/apps/api"
import { withNewest, withOlder } from "@/apps/runs"
import { sourceReader } from "@/apps/source"
import type { AppChange } from "@/events/stream"
import { errorMessage } from "@/lib/error-message"
import { useApp } from "@/store"

export const ROLLBACK_MOVED = "The app changed since this page read it. Check its revisions again before you roll back."
/** Each server's reader of revision sources. */
const readers = new WeakMap<AppsApi, (app: string, revision: string) => Promise<AppSource>>()
const NO_REVISION: SourceView = { state: "ready", source: { revision: "", files: [] } }
const LOADING_SOURCE: SourceView = { state: "loading" }

/** What moves an app's runs, occurrences, connections, pauses and health, as the events stream tells it. */
function activityKey(change: AppChange | undefined): string {
  return change === undefined ? "" : `${change.revision} ${change.activity_clock ?? ""} ${change.health_clock ?? ""}`
}

/** Calls `refresh` once at `at`, unix milliseconds, while `at` is set. */
function useRefreshAt(at: number | null, refresh: () => void) {
  const latest = useRef(refresh)
  latest.current = refresh
  useEffect(() => {
    if (at === null) return
    const timer = setTimeout(() => latest.current(), Math.max(0, at - Date.now()))
    return () => clearTimeout(timer)
  }, [at])
}

/** The apps the server runs, listed as the page opens, again as any app's revision or activity moves, and again
 * when an app's health changes with time, while `shown`. */
export function useAppsListing(shown = true) {
  const listing = useApp((state) => state.appsListing)
  const error = useApp((state) => state.appsError)
  const refresh = useApp((state) => state.refreshApps)
  const moved = useApp((state) => Object.entries(state.appChanges).map(([app, change]) => `${app} ${activityKey(change)}`).sort().join("\n"))
  const changesAt = listing?.kind === "listed" ? soonest(listing.apps.map((app) => app.changes_at)) : null
  useEffect(() => {
    if (shown) void refresh()
  }, [refresh, moved, shown])
  useRefreshAt(shown ? changesAt : null, () => void refresh())
  return { listing, error }
}

function soonest(times: (number | null)[]): number | null {
  const set = times.filter((at) => at !== null)
  return set.length === 0 ? null : Math.min(...set)
}

export type AppDetailView = { state: "loading" } | { state: "ready"; detail: AppDetail } | { state: "missing" } | { state: "off" } | { state: "failed"; message: string }

/** App `name` as the server reads it, read again as its revision, activity or state moves, and as its health
 * changes with time. The page shows what it read last while the next read runs. */
export function useAppDetail(name: string) {
  const api = useApp((state) => state.appsApi)
  const off = useApp((state) => state.appsListing?.kind === "off")
  const listed = useApp((state) => state.appsListing !== null)
  const refreshApps = useApp((state) => state.refreshApps)
  const change = useApp((state) => state.appChanges[name])
  const moved = `${activityKey(change)} ${change?.state_clock ?? ""}`
  const [view, setView] = useState<AppDetailView>({ state: "loading" })
  const [generation, setGeneration] = useState(0)

  useEffect(() => {
    if (!listed) void refreshApps()
  }, [listed, refreshApps])
  useEffect(() => {
    const cancel = new AbortController()
    api.detail(name, cancel.signal).then(
      (detail) => !cancel.signal.aborted && setView({ state: "ready", detail }),
      (error: unknown) => {
        if (cancel.signal.aborted) return
        setView(error instanceof NoApp ? { state: "missing" } : { state: "failed", message: errorMessage(error) })
      }
    )
    return () => cancel.abort()
  }, [api, name, moved, generation])

  const reload = () => setGeneration((current) => current + 1)
  useRefreshAt(view.state === "ready" ? view.detail.changes_at : null, reload)
  return {
    view: off ? ({ state: "off" } as const) : view,
    reload,
    /** Pauses or resumes `trigger`, or every trigger without one. */
    setPaused: async (paused: boolean, trigger?: string) => {
      try {
        await api.setPaused(name, paused, trigger)
      } finally {
        reload()
      }
    },
  }
}

interface Feed<T, C> {
  page: Paged<T, C> | null
  busy: boolean
  error: string | null
}

/** A list the server pages newest first: its first page as it opens and again each time `moved` changes, laid over
 * what was read so the cursor stays put, and older pages on `more`. */
function useFeed<T, C>(load: (before: C | undefined, signal?: AbortSignal) => Promise<Paged<T, C>>, key: (item: T) => string, moved: string) {
  const [feed, setFeed] = useState<Feed<T, C>>({ page: null, busy: true, error: null })
  const loader = useRef(load)
  loader.current = load

  useEffect(() => {
    const cancel = new AbortController()
    setFeed((shown) => ({ ...shown, busy: true }))
    loader.current(undefined, cancel.signal).then(
      (fresh) => !cancel.signal.aborted && setFeed((shown) => ({ page: shown.page === null ? fresh : withNewest(shown.page, fresh, key), busy: false, error: null })),
      (error: unknown) => !cancel.signal.aborted && setFeed((shown) => ({ ...shown, busy: false, error: errorMessage(error) }))
    )
    return () => cancel.abort()
  }, [moved, key])

  const next = feed.page?.next ?? null
  return {
    items: feed.page?.items ?? [],
    busy: feed.busy,
    error: feed.error,
    hasMore: next !== null,
    more: () => {
      if (next === null || feed.busy) return
      setFeed((shown) => ({ ...shown, busy: true }))
      loader.current(next).then(
        (older) =>
          setFeed((shown) => {
            const page = shown.page && withOlder(shown.page, next, older, key)
            return page ? { page, busy: false, error: null } : shown
          }),
        (error: unknown) => setFeed((shown) => (shown.page?.next === next ? { ...shown, busy: false, error: errorMessage(error) } : shown))
      )
    },
  }
}

const runKey = (run: AppRun) => run.run
const occurrenceKey = (occurrence: Occurrence) => String(occurrence.id)

/** App `app`'s runs, newest first, read again as its activity moves. */
export function useAppRuns(app: string) {
  const api = useApp((state) => state.appsApi)
  const moved = useApp((state) => activityKey(state.appChanges[app]))
  return useFeed<AppRun, string>((before, signal) => api.runs(app, before, signal), runKey, moved)
}

/** Trigger `trigger`'s occurrences, the latest first, read again as the app's activity moves. */
export function useOccurrences(app: string, trigger: string) {
  const api = useApp((state) => state.appsApi)
  const moved = useApp((state) => activityKey(state.appChanges[app]))
  return useFeed<Occurrence, string>((before, signal) => api.occurrences(app, trigger, before, signal), occurrenceKey, moved)
}

/** Reads the sessions that used app `app`, which rank first where the app adds to a session, as it
 * opens and again as the app's revision or activity moves, while `app` is set. */
export function useAppSessionUsers(app: string | null) {
  const read = useApp((state) => state.readAppSessionUsers)
  const moved = useApp((state) => (app === null ? "" : activityKey(state.appChanges[app])))
  useEffect(() => {
    if (app !== null) void read(app)
  }, [read, app, moved])
}

export type RunView = { state: "loading" } | { state: "ready"; run: AppRun } | { state: "failed"; message: string }

/** One run of app `app`, read again as the app's activity moves while it is still started. */
export function useAppRun(app: string, run: string) {
  const api = useApp((state) => state.appsApi)
  const moved = useApp((state) => activityKey(state.appChanges[app]))
  const [view, setView] = useState<RunView>({ state: "loading" })
  const settled = view.state === "ready" && view.run.status !== "started"
  useEffect(() => {
    if (settled) return
    const cancel = new AbortController()
    api.run(app, run, cancel.signal).then(
      (found) => !cancel.signal.aborted && setView({ state: "ready", run: found }),
      (error: unknown) => !cancel.signal.aborted && setView({ state: "failed", message: errorMessage(error) })
    )
    return () => cancel.abort()
  }, [api, app, run, moved, settled])
  return view
}

export type SourceView = { state: "loading" } | { state: "ready"; source: AppSource } | { state: "failed"; message: string }

function readSource(api: AppsApi, app: string, revision: string): Promise<AppSource> {
  const read = readers.get(api) ?? sourceReader(api.source)
  readers.set(api, read)
  return read(app, revision)
}

/** Every file of revision `revision` of app `app`, or none for no revision. */
export function useAppSource(app: string, revision: string | null): SourceView {
  const api = useApp((state) => state.appsApi)
  const [view, setView] = useState<SourceView & { key: string }>({ state: "loading", key: "" })
  const key = `${app}\n${revision ?? ""}`
  useEffect(() => {
    if (revision === null) return
    let current = true
    readSource(api, app, revision).then(
      (source) => current && setView({ state: "ready", source, key }),
      (error: unknown) => current && setView({ state: "failed", message: errorMessage(error), key })
    )
    return () => {
      current = false
    }
  }, [api, key])
  if (revision === null) return NO_REVISION
  return view.key === key ? view : LOADING_SOURCE
}

export type RollbackView = { state: "idle" } | { state: "busy"; revision: string } | { state: "confirm"; request: RollbackConfirmRequest } | { state: "failed"; message: string }

/** Rolls app `app` back from `expected`, the revision the page shows as active: asks the user again when the
 * server says the target reaches more, and calls `done` once the app moved. */
export function useRollback(app: string, expected: string, done: () => void) {
  const api = useApp((state) => state.appsApi)
  const [view, setView] = useState<RollbackView>({ state: "idle" })
  const send = (revision: string, approval?: string) => {
    setView({ state: "busy", revision })
    api.rollback(app, { revision, expected, approval }).then(
      () => {
        setView({ state: "idle" })
        done()
      },
      (error: unknown) => {
        if (error instanceof RollbackConfirmNeeded) return setView({ state: "confirm", request: error.request })
        setView({ state: "failed", message: error instanceof RevisionChanged ? ROLLBACK_MOVED : errorMessage(error) })
        if (error instanceof RevisionChanged) done()
      }
    )
  }
  return {
    view,
    start: (revision: string) => send(revision),
    approve: () => view.state === "confirm" && send(view.request.revision, view.request.approval),
    dismiss: () => setView({ state: "idle" }),
  }
}
