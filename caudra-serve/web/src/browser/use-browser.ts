import {
  useCallback,
  useEffect,
  useEffectEvent,
  useLayoutEffect,
  useMemo,
  useRef,
  useState
} from "react"
import { browserProjectKey } from "@/center/model"
import { usePageVisible } from "#web/hooks/use-page-visible"
import { useQuietState } from "#web/hooks/use-quiet-state"
import type { NodeId } from "@/lib/node"
import { useApp, type BrowserFallback } from "@/store"
import { useStore } from "zustand"
import { createStore, type StoreApi } from "zustand/vanilla"
import { errorMessage } from "@/lib/error-message"
import { shared } from "@/lib/share"
import type { AreaControl } from "./area-select"
import type { Frame, Viewer, ViewerEvents } from "./client"
import { connectViewer, type ConnectionState } from "./connection"
import {
  EMPTY_CONSOLE,
  consoleLog,
  type ConsoleAction,
  type ConsoleLine,
  type ConsoleLog
} from "./console"
import { browserFor, holdDiscovery } from "./discovery"
import type { DomMessage } from "./dom-messages"
import { installing, receivedDownload, startable, type BrowserDownload } from "./model"
import type {
  BrowserStatus,
  ClientMessage,
  RunStepMessage,
  ScreenshotMessage,
  ServerMessage,
  ShotArea,
  Tab,
  ViewerKind
} from "@/browser/schema"
import type { GrabControl } from "./screencast"

type AgentCursor = Extract<ServerMessage, { type: "agentCursor" }>
type PageCursorMessage = Extract<ServerMessage, { type: "cursor" }>
export type PageSize = { width: number; height: number }
const NO_LINES: ConsoleLine[] = []
const tabKeyOf = (project: string, tab: string) => `${project}:${tab}`

/** What the page's socket tells most often. Only the parts that show a value read it, so a console
 * message, a moving agent cursor, or a change to another tab leaves the rest of the page undrawn. */
interface Feed {
  tabs: Tab[]
  console: ConsoleLog
  cursor: AgentCursor | null
  /** The page's own mouse cursor under the screencast's pointer. */
  pageCursor: PageCursorMessage | null
  selection: string
  /** The newest decision of a run that drives a tab, and the page size it is in. */
  step: RunStepMessage | null
  viewport: PageSize | null
}
export type PageFeed = StoreApi<Feed>

export const pageFeed = (): PageFeed =>
  createStore<Feed>(() => ({
    tabs: [],
    console: EMPTY_CONSOLE,
    cursor: null,
    pageCursor: null,
    selection: "",
    step: null,
    viewport: null
  }))

export const useConsoleLines = (feed: PageFeed, tab: string) =>
  useStore(feed, (state) => state.console.tabs[tab] ?? NO_LINES)

export const useAgentCursor = (feed: PageFeed, tab: string) =>
  useStore(feed, (state) => (state.cursor?.tab === tab ? state.cursor : null))

export const usePageCursor = (feed: PageFeed, tab: string) =>
  useStore(feed, (state) => (state.pageCursor?.tab === tab ? state.pageCursor.cursor : null))

export const usePageSelection = (feed: PageFeed) => useStore(feed, (state) => state.selection)

/** The newest decision of run `run` on tab `tab`. */
export const useRunStep = (feed: PageFeed, tab: string, run: string | null) =>
  useStore(feed, (state) => (state.step?.tab === tab && state.step.run === run ? state.step : null))

export const usePageSize = (feed: PageFeed) => useStore(feed, (state) => state.viewport)

/** One page of `project`'s browser, or, while `page` is null, the page it
 * opens once the browser can start, in a private context when `incognito`,
 * which `onCreated` names. */
export function useBrowserPage(
  project: string,
  node: NodeId,
  page: string | null,
  incognito: boolean,
  onGrab: (payload: unknown, error: string | null) => void,
  onScreenshot: (message: ScreenshotMessage, shown: Tab | null) => void,
  onCreated: (page: string) => void
) {
  const client = useMemo(() => browserFor(project, node), [project, node])
  const visible = usePageVisible()
  const [status, setStatus] = useState<BrowserStatus | null>(null)
  const install = useApp((state) => state.browserNews[browserProjectKey(node, project)]?.install ?? null)
  /** An install that ended, after which the status is asked again for the
   * browser it left. */
  const settled = install !== null && !installing(install) ? install.state : null
  const [connection, setConnection] = useQuietState<ConnectionState>("connecting")
  const preferredKind = useApp((state) => state.browserView)
  const chooseView = useApp((state) => state.chooseBrowserView)
  const recordFallback = useApp((state) => state.fallbackBrowserView)
  const reportPages = useApp((state) => state.reportBrowserPages)
  const [capability, setCapability] = useQuietState<string | null>(null)
  const [error, setError] = useQuietState<string | null>(null)
  const [feed] = useState(pageFeed)
  const [downloads, setDownloads] = useState<BrowserDownload[]>([])
  const downloadList = useRef<BrowserDownload[]>([])
  const [finished, setFinished] = useQuietState<string | null>(null)
  const [picker, setPicker] = useQuietState<Extract<ServerMessage, { type: "picker" }> | null>(null)
  const [blocked, setBlocked] = useQuietState<Extract<ServerMessage, { type: "blockedRequests" }> | null>(null)
  const [retry, setRetry] = useState(0)
  const [grabbing, setGrabbing] = useQuietState(false)
  const [selecting, setSelecting] = useQuietState(false)
  const [shooting, setShooting] = useQuietState(false)
  const dispatchConsole = (action: ConsoleAction) =>
    feed.setState((state) => ({ console: consoleLog(state.console, action) }))
  const grabbed = useEffectEvent(onGrab)
  const shot = useEffectEvent(onScreenshot)
  const created = useEffectEvent(onCreated)
  const viewer = useRef<Viewer | null>(null)
  const frameListener = useRef<((frame: Frame) => void) | null>(null)
  const domListener = useRef<((message: DomMessage) => void) | null>(null)
  const waitingForNewTab = useRef<Set<string> | null>(null)
  const askedForPage = useRef(false)
  const keepGrabbing = useRef(false)
  const current = useStore(feed, (state) => state.tabs.find((tab) => tab.id === page) ?? null)
  const tabKey = page ? tabKeyOf(project, page) : null
  const fallback = useApp((state) => (tabKey ? state.browserFallbacks[tabKey] : undefined))
  const kind: ViewerKind = fallback ? "screencast" : preferredKind
  const currentRef = useRef(current)
  /** The page a connection opens on: its browser serves the viewer, which matters for a tab the
   * agent opened in another profile. */
  const pageRef = useRef(page)
  useLayoutEffect(() => {
    currentRef.current = current
    pageRef.current = page
  })

  const rawSend = useCallback((message: ClientMessage) => viewer.current?.send(message), [])
  const askBlocked = useCallback(() => rawSend({ type: "blockedRequests" }), [rawSend])
  const failDom = useCallback(
    (reason: BrowserFallback) => {
      const id = currentRef.current?.id
      if (id) recordFallback(tabKeyOf(project, id), reason)
    },
    [project, recordFallback]
  )
  const subscribeDom = useCallback(
    (listener: (message: DomMessage) => void) => {
      domListener.current = listener
      rawSend({ type: "domSnapshot" })
      return () => {
        if (domListener.current === listener) domListener.current = null
      }
    },
    [rawSend]
  )
  const send = useCallback(
    (message: ClientMessage) => {
      if (message.type === "newTab")
        waitingForNewTab.current = new Set(feed.getState().tabs.map((tab) => tab.id))
      rawSend(message)
    },
    [feed, rawSend]
  )
  const subscribe = useCallback((listener: (frame: Frame) => void) => {
    frameListener.current = listener
    return () => {
      if (frameListener.current === listener) frameListener.current = null
    }
  }, [])

  useEffect(() => {
    if (!visible) return
    let disposed = false
    client
      .status()
      .then((next) => {
        if (disposed) return
        setStatus((previous) => shared(previous, next))
        setError(null)
      })
      .catch((error: unknown) => {
        if (disposed) return
        setError(errorMessage(error))
        setConnection("failed")
      })
    return () => {
      disposed = true
    }
  }, [client, visible, retry, settled])
  useEffect(() => {
    if (install) setStatus((current) => current && { ...current, install })
  }, [install])

  const available = startable(status)
  useEffect(() => {
    if (!available || !visible) return
    setCapability(null)
    const release = holdDiscovery(node, project)
    /** Whether the viewer's first tab list has arrived. The server sends it before reading any
     * request, so none of its tabs is a new one asked for on this connection, even one the user
     * owns. */
    let listed = false
    const socket = connectViewer((events: ViewerEvents) => client.connect(kind, events, pageRef.current ?? undefined), {
      state: (state, reason) => {
        setConnection(state)
        setError(reason ?? null)
      },
      frame: (frame) => {
        if (frameListener.current) frameListener.current(frame)
        else socket.send({ type: "ack", seq: frame.header.seq })
      },
      region: (region) => domListener.current?.({ type: "region", region }),
      message: (message) => {
        switch (message.type) {
          case "domSession":
            setCapability(message.capability)
            break
          case "domBatch":
          case "domInputResult":
            domListener.current?.(message)
            break
          case "domFallback":
            failDom(message.reason)
            break
          case "tabs": {
            const waiting = waitingForNewTab.current
            if (waiting && !listed) for (const tab of message.tabs) waiting.add(tab.id)
            const opened =
              listed &&
              waiting &&
              message.tabs.find((tab) => !waiting.has(tab.id) && tab.owner === "user")
            listed = true
            if (opened) {
              waitingForNewTab.current = null
              created(opened.id)
            }
            feed.setState((state) => ({
              tabs: shared(state.tabs, message.tabs),
              console: consoleLog(state.console, {
                type: "keep",
                tabs: message.tabs.map((tab) => tab.id)
              })
            }))
            reportPages(node, project, message.tabs)
            break
          }
          case "agentCursor":
            feed.setState({ cursor: message })
            break
          case "cursor":
            feed.setState({ pageCursor: message })
            break
          case "runStep":
            feed.setState({ step: message })
            break
          case "viewport":
            feed.setState({ viewport: { width: message.width, height: message.height } })
            break
          case "picker":
            setPicker(message)
            break
          case "console":
            dispatchConsole({ type: "add", tab: message.tab, entry: message.entry })
            break
          case "blockedRequests":
            setBlocked(message)
            break
          case "grab": {
            const kept = keepGrabbing.current
            if (kind === "screencast") {
              if (kept) socket.send({ type: "grab", on: true })
              else setGrabbing(false)
            }
            keepGrabbing.current = false
            grabbed(message.payload, message.error)
            break
          }
          case "screenshot":
            setShooting(false)
            shot(message, currentRef.current)
            break
          case "selection":
            feed.setState({ selection: message.text })
            break
          case "download": {
            const received = receivedDownload(downloadList.current, message)
            downloadList.current = received.items
            setDownloads(received.items)
            if (received.finished) setFinished(message.download.guid)
            break
          }
          case "error":
            waitingForNewTab.current = null
            setGrabbing(false)
            setShooting(false)
            setError(message.message)
            break
          case "restarted":
            setGrabbing(false)
            setShooting(false)
            setError(message.reason)
            break
        }
      }
    })
    viewer.current = socket
    return () => {
      socket.close()
      release()
      viewer.current = null
      waitingForNewTab.current = null
    }
  }, [client, available, visible, retry, kind, failDom, node, project, reportPages, feed])
  useEffect(() => {
    if (connection === "live" && page) rawSend({ type: "attach", id: page })
    else if (connection === "live" && !askedForPage.current) {
      askedForPage.current = true
      send({ type: "newTab", incognito })
    }
    setPicker(null)
    feed.setState({ cursor: null, pageCursor: null, selection: "", step: null })
    setGrabbing(false)
    setSelecting(false)
    setShooting(false)
    keepGrabbing.current = false
  }, [page, incognito, connection, rawSend, send, visible, feed])
  const screencastGrabbing =
    grabbing && kind === "screencast" && current?.owner === "agent" && !current.driving
  useEffect(() => {
    if (!screencastGrabbing) return
    rawSend({ type: "grab", on: false })
    setGrabbing(false)
  }, [screencastGrabbing, rawSend])
  const grab = (on: boolean) => {
    keepGrabbing.current = false
    setGrabbing(on)
    if (on) setSelecting(false)
    if (kind === "screencast") send({ type: "grab", on })
  }
  const screenshot = (area: ShotArea) => {
    setSelecting(false)
    setShooting(true)
    send({ type: "screenshot", area })
  }
  const selectArea = (on: boolean) => {
    if (on && grabbing) grab(false)
    setSelecting(on)
  }

  return {
    client,
    status,
    connection,
    kind,
    chooseView: (next: ViewerKind) => chooseView(next, tabKey),
    fallback,
    dom: { capability, frameTicket: client.domFrame, subscribe: subscribeDom, fallback: failDom },
    error,
    current,
    feed,
    downloads,
    /** The download that finished while this page watched, until the notice of it is dismissed. */
    finished: downloads.find((item) => item.guid === finished) ?? null,
    dismissFinished: () => setFinished(null),
    picker,
    blockedRequests: blocked && blocked.tab === current?.id ? blocked.requests : null,
    askBlocked,
    grab: {
      on: grabbing,
      /** Chromium leaves inspect mode after each pick, so the screencast turns it on again once
       * the pick is read. The DOM view keeps its own grab mode. `keep` says the user picks on, as
       * a Shift-click does. */
      pick: (keep: boolean) => {
        keepGrabbing.current = keep
        if (kind !== "screencast" && !keep) setGrabbing(false)
      },
      cancel: () => grab(false)
    } satisfies GrabControl,
    setGrab: grab,
    shooting,
    screenshot,
    selecting,
    selectArea,
    area: selecting
      ? ({ select: screenshot, cancel: () => setSelecting(false) } satisfies AreaControl)
      : null,
    clearConsole: () => {
      if (current) dispatchConsole({ type: "clear", tab: current.id })
    },
    send,
    rawSend,
    subscribe,
    setError,
    dismissPicker: () => setPicker(null),
    refresh: () => setRetry((value) => value + 1),
    visible
  }
}

export type BrowserSession = ReturnType<typeof useBrowserPage>
