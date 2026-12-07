import { useEffect, useRef, useState } from "react"
import { ExternalLinkIcon, MaximizeIcon, MinimizeIcon, RefreshCwIcon, XIcon } from "lucide-react"

import { RevisionChanged, type AppSummary, type Confirmation, type ConfirmRequest } from "@/apps/api"
import { listedApp, useApp } from "@/store"
import { TAB_RELOADED } from "#web/center/place-tab"
import { useResolvedTheme } from "#web/components/theme"
import { frameBridge, runTool, type FrameBridge } from "./bridge"
import { ConfirmDialog } from "./confirm-dialog"
import { changed, theme as themeMessage } from "./protocol"

/** How long a frame has to render the app, or say it cannot, before the page gives up on it. */
export const LOAD_TIMEOUT_MS = 15_000
/** The most error reports the page keeps from one frame. */
const MAX_REPORTS = 5
export const LOADING = "Loading app…"
export const APPS_OFF = "Apps are off on this server. Turn on experimental.apps to use them."
export const NO_UI = "This app has no UI."
export const LOAD_TIMED_OUT = "The app's UI did not start. Reload it to try again."
export const LEFT_PAGE = "The app's UI left its page. Reload it to try again."

type Frame = { status: "loading" } | { status: "ready"; url: string } | { status: "failed"; message: string }
type Ask = { id: number; request: ConfirmRequest; answer: (confirmation: Confirmation | null) => void }

export function appPageHref(app: string): string {
  return `/app/${encodeURIComponent(app)}`
}

function noApp(app: string): string {
  return `No app named ${app} is installed.`
}

function Placeholder({ text, reload }: { text: string; reload?: () => void }) {
  return (
    <div className="absolute inset-0 flex flex-col items-center justify-center gap-2 bg-background p-6 text-center text-sm text-muted-foreground" role="status">
      <p>{text}</p>
      {reload && (
        <button className="media-action" onClick={reload}>
          Reload
        </button>
      )}
    </div>
  )
}

/** App `app`'s UI in a sandboxed frame of its own origin, which reaches the app's tools only through this page.
 * Each revision and each reload mounts a frame of its own, with a new single-use address. While
 * `shown` is false the frame keeps running, but asks the user nothing. */
export function AppView({ app, page = false, shown = true }: { app: string; page?: boolean; shown?: boolean }) {
  const listing = useApp((state) => state.appsListing)
  const listError = useApp((state) => state.appsError)
  const summary = useApp((state) => listedApp(state, app))
  const refreshApps = useApp((state) => state.refreshApps)
  const revision = summary?.ui ? summary.revision : null
  const [generation, setGeneration] = useState(0)
  const [fullscreen, setFullscreen] = useState(false)
  const box = useRef<HTMLDivElement>(null)

  useEffect(() => {
    if (listing === null) void refreshApps()
  }, [listing, refreshApps])
  useEffect(() => {
    const change = () => setFullscreen(document.fullscreenElement === box.current && box.current !== null)
    document.addEventListener("fullscreenchange", change)
    return () => document.removeEventListener("fullscreenchange", change)
  }, [])

  const reload = () => setGeneration((value) => value + 1)
  const placeholder =
    listing === null ? (listError ?? LOADING) : listing.kind === "off" ? APPS_OFF : summary === undefined ? noApp(app) : !summary.ui ? NO_UI : null
  return (
    <section aria-label={app} className="flex min-h-0 flex-1 flex-col" data-testid="app-view" data-app={app}>
      <div className="flex min-h-9 shrink-0 items-center gap-1 border-b px-2">
        <span className="min-w-0 flex-1 truncate text-sm" title={summary?.description}>
          <span className="font-medium">{app}</span>
          {summary?.description && <span className="ml-2 text-muted-foreground">{summary.description}</span>}
        </span>
        <button className="media-action" aria-label="Reload app" disabled={revision === null} onClick={reload}>
          <RefreshCwIcon className="size-4" />
        </button>
        {document.fullscreenEnabled && (
          <button className="media-action" aria-label="Enter fullscreen" disabled={revision === null} onClick={() => void box.current?.requestFullscreen().catch(() => {})}>
            <MaximizeIcon className="size-4" />
          </button>
        )}
        {!page && (
          <button className="media-action" aria-label="Open app in new browser tab" onClick={() => void window.open(appPageHref(app), "_blank", "noopener,noreferrer")}>
            <ExternalLinkIcon className="size-4" />
          </button>
        )}
      </div>
      <div ref={box} className="relative flex min-h-0 flex-1 flex-col bg-background">
        {summary !== undefined && revision !== null && <AppFrame key={`${app}\n${revision}\n${generation}`} app={app} summary={summary} shown={shown} reload={reload} />}
        {placeholder !== null && <Placeholder text={placeholder} />}
        {fullscreen && (
          <button className="media-action media-frame-exit" onClick={() => void document.exitFullscreen().catch(() => {})}>
            <MinimizeIcon className="size-4" />
            Exit fullscreen
          </button>
        )}
      </div>
    </section>
  )
}

/** One frame of one revision of the app, from its ticket until the page lets it go. */
function AppFrame({ app, summary, shown, reload }: { app: string; summary: AppSummary; shown: boolean; reload: () => void }) {
  const stateClock = useApp((state) => {
    const change = state.appChanges[app]
    return change?.revision === summary.revision ? change.state_clock : null
  })
  const api = useApp((state) => state.appsApi)
  const refreshApps = useApp((state) => state.refreshApps)
  const resolvedTheme = useResolvedTheme()
  const [frame, setFrame] = useState<Frame>({ status: "loading" })
  const [ready, setReady] = useState(false)
  const [mounted, setMounted] = useState(false)
  const [reports, setReports] = useState<string[]>([])
  const [asks, setAsks] = useState<Ask[]>([])
  const element = useRef<HTMLIFrameElement>(null)
  const bridge = useRef<FrameBridge | null>(null)
  const loads = useRef(0)
  const asked = useRef(0)
  const url = frame.status === "ready" ? frame.url : null
  const { revision } = summary

  useEffect(() => {
    const controller = new AbortController()
    let minted: string | null = null
    const release = (frame: string) => void api.releaseFrame(app, frame).catch(() => {})
    api.frameTicket(app, revision, controller.signal).then(
      (ticket) => {
        if (controller.signal.aborted) return release(ticket.frame)
        minted = ticket.frame
        setFrame({ status: "ready", url: ticket.url })
      },
      (error: unknown) => {
        if (controller.signal.aborted) return
        if (error instanceof RevisionChanged) void refreshApps()
        else setFrame({ status: "failed", message: error instanceof Error ? error.message : String(error) })
      }
    )
    return () => {
      controller.abort()
      if (minted !== null) release(minted)
    }
  }, [app, revision, api, refreshApps])

  const ask = (request: ConfirmRequest, signal: AbortSignal) =>
    new Promise<Confirmation | null>((resolve) => {
      if (document.fullscreenElement) void document.exitFullscreen().catch(() => {})
      const entry: Ask = {
        id: ++asked.current,
        request,
        answer: (confirmation) => {
          signal.removeEventListener("abort", drop)
          setAsks((current) => current.filter((other) => other !== entry))
          resolve(confirmation)
        },
      }
      const drop = () => entry.answer(null)
      signal.addEventListener("abort", drop, { once: true })
      setAsks((current) => [...current, entry])
    })
  useEffect(() => {
    if (url === null) return
    loads.current = 0
    const opened = frameBridge({
      frame: () => element.current?.contentWindow ?? null,
      tools: new Set(summary.tools.map((tool) => tool.name)),
      run: (tool, input, signal) => runTool({ api, app, revision, confirm: ask, changed: () => void refreshApps() }, tool, input, signal),
      ready: () => setReady(true),
      mounted: () => setMounted(true),
      failed: (message) => setReports((current) => [...current.slice(1 - MAX_REPORTS), message]),
      left: () => setFrame({ status: "failed", message: LEFT_PAGE }),
    })
    bridge.current = opened
    const listener = (event: MessageEvent) => opened.receive(event)
    window.addEventListener("message", listener)
    return () => {
      window.removeEventListener("message", listener)
      opened.close()
      bridge.current = null
    }
  }, [url])
  useEffect(() => {
    if (url === null || mounted) return
    const timeout = setTimeout(() => {
      bridge.current?.close()
      setFrame({ status: "failed", message: LOAD_TIMED_OUT })
    }, LOAD_TIMEOUT_MS)
    return () => clearTimeout(timeout)
  }, [url, mounted])
  useEffect(() => {
    const frame = element.current
    if (frame === null) return
    const reloaded = (event: Event) => {
      if (event.target instanceof Node && event.target.contains(frame)) reload()
    }
    document.addEventListener(TAB_RELOADED, reloaded)
    return () => document.removeEventListener(TAB_RELOADED, reloaded)
  }, [url, reload])
  useEffect(() => {
    if (ready) bridge.current?.send(themeMessage(resolvedTheme))
  }, [ready, resolvedTheme])
  useEffect(() => {
    if (ready && stateClock !== null) bridge.current?.send(changed(stateClock))
  }, [ready, stateClock])

  const loaded = () => {
    loads.current += 1
    if (loads.current < 2) return
    bridge.current?.close()
    setFrame({ status: "failed", message: LEFT_PAGE })
  }
  return (
    <>
      {reports.length > 0 && (
        <div role="alert" className="flex shrink-0 items-start gap-2 border-b px-3 py-2 text-xs text-destructive" data-testid="app-error">
          <ul className="min-w-0 flex-1">
            {reports.map((report, index) => (
              <li key={index} className="break-words">
                {report}
              </li>
            ))}
          </ul>
          <button className="media-action" aria-label="Dismiss errors" onClick={() => setReports([])}>
            <XIcon className="size-4" />
          </button>
        </div>
      )}
      <div className="relative flex min-h-0 flex-1 flex-col">
        {url !== null && (
          <iframe
            ref={element}
            src={url}
            title={app}
            sandbox="allow-scripts allow-forms"
            referrerPolicy="no-referrer"
            className="min-h-0 w-full flex-1 border-0"
            data-testid="app-frame"
            onLoad={loaded}
          />
        )}
        {frame.status === "failed" ? <Placeholder text={frame.message} reload={reload} /> : !mounted && <Placeholder text={LOADING} />}
      </div>
      {shown && asks[0] && <ConfirmDialog key={asks[0].id} app={app} request={asks[0].request} answer={asks[0].answer} />}
    </>
  )
}
